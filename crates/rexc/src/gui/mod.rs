//! A Ghostty-style GTK4/libadwaita window attached to one Rex session.
//!
//! One window shows one Rex session. The header shows the session and the
//! active Rex window; the drawing area shows that window's blocks.

mod backend;
mod keycodes;
mod keys;
mod paint;
mod sessions;
mod tabs;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use adw::prelude::*;
use ghostty_vt::render::RenderState;
use gtk::{gdk, glib, pango};
use rex_proto::Endpoint;
use rex_proto::types::View;
use tokio::sync::mpsc;

use crate::layout::{self, Plan, Rect};
use backend::{Cmd, Panes, Ui};

const APP_ID: &str = "dev.rexc.Rexc";
const PAD: (f64, f64) = (4.0, 4.0);
const DEFAULT_FONT: &str = "Monospace 12";

pub struct Options {
    pub endpoint: Endpoint,
    pub session: Option<String>,
}

pub fn run(rt: &tokio::runtime::Runtime, opts: Options) -> anyhow::Result<()> {
    adw::init()?;
    // The name desktops show when there is no desktop entry to read it from.
    glib::set_application_name("Rexc");
    let app = adw::Application::builder().application_id(APP_ID).flags(gtk::gio::ApplicationFlags::NON_UNIQUE).build();
    let opts = Rc::new(RefCell::new(Some(opts)));
    let handle = rt.handle().clone();
    app.connect_activate(move |app| {
        if let Some(opts) = opts.borrow_mut().take() {
            build_window(app, &handle, opts);
        }
    });
    // GTK must not see our own command-line arguments.
    let code = app.run_with_args::<&str>(&["rexc"]);
    if code != glib::ExitCode::SUCCESS {
        anyhow::bail!("the application exited with {code:?}");
    }
    Ok(())
}

struct State {
    view: Option<View>,
    panes: Panes,
    renders: HashMap<String, RenderState>,
    metrics: paint::Metrics,
    plan: Plan,
    grid: (u16, u16),
    visible: Vec<(String, u16, u16)>,
    cmd: mpsc::UnboundedSender<Cmd>,
    im: gtk::IMMulticontext,
    preedit: String,
    in_key_event: bool,
    committed: Option<String>,
    window_focused: bool,
    notice: Option<String>,
    /// The pointer's last position over the drawing area.
    pointer: (f64, f64),
    /// Wheel movement not yet turned into whole rows.
    scroll_acc: f64,
    /// A mouse button held down over a pane.
    drag: Option<Drag>,
    /// The pane that holds the current selection, if any.
    selected_block: Option<String>,
    /// The cell of the last motion report, so moves within a cell send
    /// nothing.
    last_motion: Option<(String, u16, u16)>,
    /// The font size the window started with, in Pango units.
    base_font_size: i32,
    /// The header's session menu, which Ctrl+Shift+K opens.
    sessions_button: gtk::MenuButton,
    tabs: tabs::Tabs,
    /// The block last told it has focus (`focus` events, for programs that
    /// ask for focus reports and for the server's mouse handling).
    focus_sent: Option<String>,
}

/// A mouse button held down over a pane.
struct Drag {
    block_id: String,
    rect: Rect,
    button: u32,
    /// The program in the pane gets the mouse; otherwise this selects.
    report: bool,
}

fn button_name(button: u32) -> Option<&'static str> {
    match button {
        1 => Some("left"),
        2 => Some("middle"),
        3 => Some("right"),
        _ => None,
    }
}

impl State {
    fn active_window(&self) -> Option<&rex_proto::types::Window> {
        let view = self.view.as_ref()?;
        view.windows
            .iter()
            .find(|w| Some(&w.window_id) == view.active_window_id.as_ref())
            .or(view.windows.first())
    }

    fn focused_block(&self) -> Option<String> {
        let w = self.active_window()?;
        w.zoomed_block_id.clone().or_else(|| w.focused_block_id.clone())
    }

    /// Recompute the layout for the current size and view, and tell the
    /// backend which blocks are visible at what size.
    fn relayout(&mut self, width: i32, height: i32) {
        let cols = (((width as f64 - 2.0 * PAD.0) / self.metrics.cell_w).floor()).max(1.0) as u16;
        let rows = (((height as f64 - 2.0 * PAD.1) / self.metrics.cell_h).floor()).max(1.0) as u16;
        self.grid = (cols, rows);
        let Some(window) = self.active_window() else { return };
        self.plan = layout::plan(window, Rect { x: 0, y: 0, w: cols, h: rows });
        let visible: Vec<_> = self.plan.placements.iter().map(|p| (p.block_id.clone(), p.rect.w, p.rect.h)).collect();
        if visible != self.visible {
            self.visible = visible.clone();
            self.renders.retain(|b, _| visible.iter().any(|(v, _, _)| v == b));
            let session_id = self.view.as_ref().and_then(|v| v.session_id.clone()).unwrap_or_default();
            let _ = self.cmd.send(Cmd::Visible { session_id, blocks: visible, cell_px: self.cell_px() });
        }
    }

    /// Tell blocks when they gain or lose focus: the focused block of the
    /// active window has it while this window does.
    fn sync_focus(&mut self) {
        let want = if self.window_focused { self.focused_block() } else { None };
        if want == self.focus_sent {
            return;
        }
        let focus = |block: &str, action: &str| Cmd::Event {
            block_id: block.to_owned(),
            event: serde_json::json!({"type": "focus", "payload": {"action": action}}),
        };
        // A block that closed has nothing to tell.
        if let Some(old) = self.focus_sent.take()
            && self.view.as_ref().is_some_and(|v| v.blocks().any(|(_, b)| b.block_id == old))
        {
            self.send(focus(&old, "out"));
        }
        if let Some(new) = &want {
            self.send(focus(new, "in"));
        }
        self.focus_sent = want;
    }

    /// Change the font size to `size` Pango units (clamped to 4–72 pt), and
    /// lay the panes out again for the new cell size.
    fn set_font_size(&mut self, area: &gtk::DrawingArea, size: i32) {
        let size = size.clamp(4 * pango::SCALE, 72 * pango::SCALE);
        if size == self.metrics.font.size() {
            return;
        }
        let mut font = self.metrics.font.clone();
        font.set_size(size);
        self.metrics = paint::Metrics::new(&area.pango_context(), font);
        // Resend sizes even if the grid happens to stay the same: the cell
        // size in pixels changed.
        self.visible.clear();
        self.relayout(area.width(), area.height());
        area.queue_draw();
    }

    fn send(&self, cmd: Cmd) {
        let _ = self.cmd.send(cmd);
    }

    /// The block drawn at widget coordinates (x, y).
    fn block_at(&self, x: f64, y: f64) -> Option<String> {
        let col = ((x - PAD.0) / self.metrics.cell_w).floor();
        let row = ((y - PAD.1) / self.metrics.cell_h).floor();
        if col < 0.0 || row < 0.0 {
            return None;
        }
        let (col, row) = (col as u16, row as u16);
        self.plan
            .placements
            .iter()
            .rev()
            .find(|p| col >= p.rect.x && col < p.rect.right() && row >= p.rect.y && row < p.rect.bottom())
            .map(|p| p.block_id.clone())
    }

    /// A cell's size in whole pixels, as the server and selection see it.
    fn cell_px(&self) -> (u16, u16) {
        (self.metrics.cell_w.round().max(1.0) as u16, self.metrics.cell_h.round().max(1.0) as u16)
    }

    /// The pointer relative to a pane: the cell under it, clamped to the
    /// pane, and its position in the pane in whole-pixel cell units.
    fn pointer_in(&self, rect: Rect, x: f64, y: f64) -> ghostty_vt::Pointer {
        let m = &self.metrics;
        let (cw, ch) = self.cell_px();
        let cx = (x - PAD.0) / m.cell_w - rect.x as f64;
        let cy = (y - PAD.1) / m.cell_h - rect.y as f64;
        let col = cx.floor().clamp(0.0, rect.w.saturating_sub(1) as f64) as u16;
        let row = cy.floor().clamp(0.0, rect.h.saturating_sub(1) as f64) as u16;
        ghostty_vt::Pointer { col, row, x: (cx * cw as f64).max(0.0), y: (cy * ch as f64).max(0.0) }
    }

    fn geometry(&self, rect: Rect) -> ghostty_vt::Geometry {
        let (cw, ch) = self.cell_px();
        ghostty_vt::Geometry { columns: rect.w as u32, cell_width: cw as u32, padding_left: 0, height: rect.h as u32 * ch as u32 }
    }

    /// Whether mouse input to this block goes to its program: it asked for
    /// mouse events and Shift isn't held (Shift selects, as in Ghostty).
    fn reports_mouse(&self, block_id: &str, mods: gdk::ModifierType) -> bool {
        !mods.contains(gdk::ModifierType::SHIFT_MASK) && self.with_term(block_id, |t| t.mouse_tracking()).unwrap_or(false)
    }

    /// Send a mouse event. Positions are cells; `held` is the button still
    /// down after the event, which makes motion a drag.
    fn send_mouse(&self, block_id: &str, action: &str, button: Option<&str>, held: Option<&str>, p: ghostty_vt::Pointer, mods: gdk::ModifierType) {
        let mut payload = serde_json::json!({"action": action, "x": p.col, "y": p.row, "mods": keys::mods(mods)});
        if let Some(b) = button {
            payload["button"] = b.into();
        }
        if let Some(b) = held {
            payload["buttons"] = serde_json::json!({ b: true });
        }
        tracing::debug!(%payload, "mouse");
        self.send(Cmd::Event { block_id: block_id.to_owned(), event: serde_json::json!({"type": "mouse", "payload": payload}) });
    }

    /// Copy the selection to `clipboard`. Returns false without one.
    fn copy_selection(&self, clipboard: &gdk::Clipboard) -> bool {
        let Some(block) = self.selected_block.clone().or_else(|| self.focused_block()) else { return false };
        match self.with_term(&block, |t| t.selection_text()).flatten() {
            Some(text) if !text.is_empty() => {
                clipboard.set_text(&text);
                true
            }
            _ => false,
        }
    }

    /// Put on the clipboards what programs copied with OSC 52, as Ghostty
    /// does: Claude Code and editors copy their own selection this way.
    fn apply_clipboard_writes(&self, area: &gtk::DrawingArea) {
        let panes: Vec<_> = self.panes.lock().unwrap().values().cloned().collect();
        for pane in panes {
            let writes = pane.lock().unwrap().term.as_mut().map(|t| t.take_clipboard_writes()).unwrap_or_default();
            for w in writes {
                tracing::debug!(to = ?w.target, len = w.text.len(), "program clipboard write");
                match w.target {
                    ghostty_vt::ClipboardTarget::Standard => area.clipboard().set_text(&w.text),
                    ghostty_vt::ClipboardTarget::Primary => area.primary_clipboard().set_text(&w.text),
                }
            }
        }
    }

    fn with_term<R>(&self, block_id: &str, f: impl FnOnce(&mut ghostty_vt::Terminal) -> R) -> Option<R> {
        let pane = self.panes.lock().unwrap().get(block_id).cloned()?;
        let mut ps = pane.lock().unwrap();
        ps.term.as_mut().map(f)
    }

    /// Scroll a pane by `rows`, the way Ghostty does: programs on the
    /// alternate screen that allow it get arrow keys, everything else
    /// scrolls the local history.
    fn scroll_block(&self, block_id: &str, rows: isize) {
        let arrows = self
            .with_term(block_id, |t| {
                if t.alternate_screen() && t.mode(1007, false) {
                    true
                } else {
                    t.scroll(rows);
                    false
                }
            })
            .unwrap_or(false);
        if arrows {
            for _ in 0..rows.unsigned_abs() {
                self.send(Cmd::KeyTo { block_id: block_id.to_owned(), key: keys::arrow_event(rows < 0) });
            }
        }
    }
}

fn build_window(app: &adw::Application, rt: &tokio::runtime::Handle, opts: Options) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ui_tx, ui_rx) = async_channel::bounded::<Ui>(64);
    let panes: Panes = Arc::new(Mutex::new(HashMap::new()));
    rt.spawn(backend::run(
        backend::Options { endpoint: opts.endpoint, session: opts.session },
        cmd_rx,
        ui_tx,
        panes.clone(),
    ));

    let area = gtk::DrawingArea::new();
    area.set_focusable(true);
    area.set_hexpand(true);
    area.set_vexpand(true);
    let font = pango::FontDescription::from_string(DEFAULT_FONT);
    let metrics = paint::Metrics::new(&area.pango_context(), font);
    let base_font_size = metrics.font.size();
    let im = gtk::IMMulticontext::new();
    im.set_client_widget(Some(&area));
    im.set_use_preedit(true);

    let sessions_menu = sessions::SessionMenu::new(cmd_tx.clone());
    let tabs = tabs::Tabs::new(cmd_tx.clone());
    let state = Rc::new(RefCell::new(State {
        view: None,
        panes,
        renders: HashMap::new(),
        metrics,
        plan: Plan::default(),
        grid: (0, 0),
        visible: Vec::new(),
        cmd: cmd_tx,
        im: im.clone(),
        preedit: String::new(),
        in_key_event: false,
        committed: None,
        window_focused: true,
        notice: None,
        pointer: (0.0, 0.0),
        scroll_acc: 0.0,
        drag: None,
        selected_block: None,
        last_motion: None,
        focus_sent: None,
        base_font_size,
        sessions_button: sessions_menu.button.clone(),
        tabs: tabs.clone(),
    }));

    let header = adw::HeaderBar::new();
    let menu = &sessions_menu;
    header.set_title_widget(Some(&menu.button));
    {
        // After picking a session, or closing the menu, type again.
        let area = area.clone();
        menu.popover.connect_closed(move |_| {
            area.grab_focus();
        });
    }
    let new_tab = gtk::Button::from_icon_name("tab-new-symbolic");
    new_tab.set_tooltip_text(Some("New Tab (Ctrl+Shift+T)"));
    {
        let state = state.clone();
        new_tab.connect_clicked(move |_| state.borrow().send(Cmd::NewTab));
    }
    header.pack_start(&new_tab);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&tabs.bar);
    let toast = adw::ToastOverlay::new();
    toast.set_child(Some(&area));
    toolbar.set_content(Some(&toast));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .default_width(960)
        .default_height(640)
        .content(&toolbar)
        .title("rexc")
        .build();

    // Drawing.
    {
        let state = state.clone();
        area.set_draw_func(move |area, cr, w, h| draw(&mut state.borrow_mut(), area, cr, w, h));
    }
    {
        let state = state.clone();
        area.connect_resize(move |area, w, h| {
            state.borrow_mut().relayout(w, h);
            area.queue_draw();
        });
    }

    // Keyboard and input method.
    {
        let state = state.clone();
        im.connect_commit(move |_, text| {
            let mut st = state.borrow_mut();
            if st.in_key_event {
                st.committed = Some(text.to_owned());
            } else {
                st.send(Cmd::Key(keys::text_event(text)));
            }
        });
    }
    {
        let state = state.clone();
        let area = area.clone();
        im.connect_preedit_changed(move |im| {
            let (text, _, _) = im.preedit_string();
            state.borrow_mut().preedit = text.to_string();
            area.queue_draw();
        });
    }
    let keyc = gtk::EventControllerKey::new();
    {
        let state = state.clone();
        let area = area.clone();
        keyc.connect_key_pressed(move |ctl, keyval, keycode, mods| on_key(&state, &area, ctl, keyval, keycode, mods));
    }
    {
        let state = state.clone();
        keyc.connect_key_released(move |ctl, _, _, _| {
            if let Some(ev) = ctl.current_event() {
                let im = state.borrow().im.clone();
                im.filter_keypress(&ev);
            }
        });
    }
    area.add_controller(keyc);

    let focus = gtk::EventControllerFocus::new();
    {
        let state = state.clone();
        let area = area.clone();
        focus.connect_enter(move |_| {
            let mut st = state.borrow_mut();
            st.window_focused = true;
            st.im.focus_in();
            st.sync_focus();
            area.queue_draw();
        });
    }
    {
        let state = state.clone();
        let area = area.clone();
        focus.connect_leave(move |_| {
            let mut st = state.borrow_mut();
            st.window_focused = false;
            st.im.focus_out();
            st.sync_focus();
            area.queue_draw();
        });
    }
    area.add_controller(focus);

    // Mouse buttons: focus the pane, then report to the program or select.
    let drag = gtk::GestureDrag::new();
    drag.set_button(0);
    {
        let state = state.clone();
        let area = area.clone();
        drag.connect_drag_begin(move |g, x, y| {
            area.grab_focus();
            mouse_press(&state, &area, g.current_button(), g.current_event_state(), x, y);
        });
    }
    {
        let state = state.clone();
        let area = area.clone();
        drag.connect_drag_update(move |g, dx, dy| {
            let Some((sx, sy)) = g.start_point() else { return };
            mouse_drag(&state, &area, g.current_event_state(), sx + dx, sy + dy);
        });
    }
    {
        let state = state.clone();
        let area = area.clone();
        drag.connect_drag_end(move |g, dx, dy| {
            let Some((sx, sy)) = g.start_point() else { return };
            mouse_release(&state, &area, g.current_event_state(), sx + dx, sy + dy);
        });
    }
    area.add_controller(drag);

    // Track the pointer for the wheel, and report bare motion to programs
    // that want every move (mode 1003).
    let motion = gtk::EventControllerMotion::new();
    {
        let state = state.clone();
        motion.connect_motion(move |ctl, x, y| {
            let mut st = state.borrow_mut();
            st.pointer = (x, y);
            if st.drag.is_some() {
                return;
            }
            let Some(block) = st.block_at(x, y) else { return };
            let mods = ctl.current_event_state();
            if !st.reports_mouse(&block, mods) || st.with_term(&block, |t| t.mode(1003, false)) != Some(true) {
                return;
            }
            let Some(rect) = st.plan.rect_of(&block) else { return };
            let p = st.pointer_in(rect, x, y);
            let cell = Some((block.clone(), p.col, p.row));
            if st.last_motion != cell {
                st.last_motion = cell;
                st.send_mouse(&block, "motion", None, None, p, mods);
            }
        });
    }
    area.add_controller(motion);
    let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    {
        let state = state.clone();
        let area = area.clone();
        scroll.connect_scroll(move |ctl, _dx, dy| {
            let mut st = state.borrow_mut();
            // A wheel notch is three rows; touchpads report pixels.
            let rows = match ctl.unit() {
                gdk::ScrollUnit::Surface => dy / st.metrics.cell_h,
                _ => dy * 3.0,
            };
            st.scroll_acc += rows;
            let whole = st.scroll_acc.trunc();
            st.scroll_acc -= whole;
            if whole != 0.0 {
                let (x, y) = st.pointer;
                let mods = ctl.current_event_state();
                if let Some(block) = st.block_at(x, y).or_else(|| st.focused_block()) {
                    let rect = st.plan.rect_of(&block);
                    if let Some(rect) = rect
                        && st.reports_mouse(&block, mods)
                    {
                        // Rows, positive down, as GTK reports them.
                        let p = st.pointer_in(rect, x, y);
                        let event = serde_json::json!({"type": "wheel", "payload": {
                            "x": p.col, "y": p.row, "delta_y": whole, "mods": keys::mods(mods),
                        }});
                        st.send(Cmd::Event { block_id: block, event });
                    } else {
                        st.scroll_block(&block, whole as isize);
                        area.queue_draw();
                    }
                }
            }
            glib::Propagation::Stop
        });
    }
    area.add_controller(scroll);

    // Messages from the backend.
    {
        let state = state.clone();
        let area = area.clone();
        let window = window.clone();
        glib::spawn_future_local(async move {
            while let Ok(msg) = ui_rx.recv().await {
                match msg {
                    Ui::Redraw => {
                        state.borrow().apply_clipboard_writes(&area);
                        area.queue_draw();
                    }
                    Ui::Sessions { sessions, current } => sessions_menu.update(&sessions, &current),
                    Ui::Title { block_id, title } => {
                        tabs.set_title(block_id, title);
                        show_titles(&state.borrow(), &tabs, &sessions_menu, &window);
                    }
                    Ui::Program { block_id, name } => {
                        tabs.set_program(block_id, name);
                        show_titles(&state.borrow(), &tabs, &sessions_menu, &window);
                    }
                    Ui::View(view) => {
                        {
                            let mut st = state.borrow_mut();
                            // Another session: nothing selected, dragged, or
                            // focused carries over.
                            if st.view.as_ref().map(|v| &v.session_id) != Some(&view.session_id) {
                                tabs.clear_titles();
                                st.selected_block = None;
                                st.drag = None;
                                st.last_motion = None;
                                st.focus_sent = None;
                                st.visible.clear();
                                st.renders.clear();
                            }
                            st.view = Some(*view);
                            st.relayout(area.width(), area.height());
                            st.sync_focus();
                        }
                        if let Some(view) = state.borrow().view.as_ref() {
                            tabs.sync(view);
                        }
                        show_titles(&state.borrow(), &tabs, &sessions_menu, &window);
                        area.queue_draw();
                    }
                    Ui::Notice(text) => {
                        tracing::warn!("{text}");
                        state.borrow_mut().notice = Some(text.clone());
                        toast.add_toast(adw::Toast::new(&text));
                    }
                    Ui::Ended(reason) => {
                        tracing::info!("session ended: {reason}");
                        eprintln!("rexc: {reason}");
                        window.close();
                        break;
                    }
                }
            }
        });
    }

    window.present();
    area.grab_focus();
}

/// Name the session in the header, and it and its shown tab in the window title.
fn show_titles(st: &State, tabs: &tabs::Tabs, menu: &sessions::SessionMenu, window: &adw::ApplicationWindow) {
    let session = st.view.as_ref().map(|v| v.label.as_str()).filter(|l| !l.is_empty()).unwrap_or("rexc");
    let tab = st.active_window().map(|w| tabs.title_of(w)).unwrap_or_default();
    menu.set_title(session);
    window.set_title(Some(&if tab.is_empty() { session.to_owned() } else { format!("{tab} — {session}") }));
}

fn mouse_press(state: &Rc<RefCell<State>>, area: &gtk::DrawingArea, button: u32, mods: gdk::ModifierType, x: f64, y: f64) {
    let mut st = state.borrow_mut();
    st.pointer = (x, y);
    let Some(block) = st.block_at(x, y) else { return };
    let Some(rect) = st.plan.rect_of(&block) else { return };
    if st.focused_block().as_deref() != Some(block.as_str()) {
        st.send(Cmd::FocusBlock(block.clone()));
    }
    let p = st.pointer_in(rect, x, y);
    if st.reports_mouse(&block, mods) {
        if let Some(name) = button_name(button) {
            st.send_mouse(&block, "press", Some(name), Some(name), p, mods);
        }
        st.last_motion = Some((block.clone(), p.col, p.row));
        st.drag = Some(Drag { block_id: block, rect, button, report: true });
        return;
    }
    match button {
        1 => {
            if let Some(prev) = st.selected_block.replace(block.clone())
                && prev != block
            {
                st.with_term(&prev, |t| t.clear_selection());
            }
            let settings = gtk::Settings::default();
            let interval_ms = settings.as_ref().map_or(400, |s| s.gtk_double_click_time()).max(1) as u64;
            let distance = settings.as_ref().map_or(5, |s| s.gtk_double_click_distance()).max(1) as f64;
            let now_ns = glib::monotonic_time() as u64 * 1000;
            st.with_term(&block, |t| t.select_press(p, now_ns, interval_ms * 1_000_000, distance));
            st.drag = Some(Drag { block_id: block, rect, button, report: false });
            area.queue_draw();
        }
        2 => {
            // Middle click pastes the primary selection, as on Linux.
            let tx = st.cmd.clone();
            area.primary_clipboard().read_text_async(None::<&gtk::gio::Cancellable>, move |res| {
                if let Ok(Some(text)) = res {
                    let _ = tx.send(Cmd::Paste { block_id: block, text: text.to_string() });
                }
            });
        }
        _ => {}
    }
}

fn mouse_drag(state: &Rc<RefCell<State>>, area: &gtk::DrawingArea, mods: gdk::ModifierType, x: f64, y: f64) {
    let mut st = state.borrow_mut();
    st.pointer = (x, y);
    let Some(d) = st.drag.as_ref() else { return };
    let (block, rect, button, report) = (d.block_id.clone(), d.rect, d.button, d.report);
    let p = st.pointer_in(rect, x, y);
    if report {
        let cell = Some((block.clone(), p.col, p.row));
        if st.last_motion != cell {
            st.last_motion = cell;
            st.send_mouse(&block, "motion", None, button_name(button), p, mods);
        }
    } else {
        // Alt+drag selects a rectangle.
        let geometry = st.geometry(rect);
        let rectangle = mods.contains(gdk::ModifierType::ALT_MASK);
        st.with_term(&block, |t| t.select_drag(p, geometry, rectangle));
        area.queue_draw();
    }
}

fn mouse_release(state: &Rc<RefCell<State>>, area: &gtk::DrawingArea, mods: gdk::ModifierType, x: f64, y: f64) {
    let mut st = state.borrow_mut();
    let Some(d) = st.drag.take() else { return };
    let p = st.pointer_in(d.rect, x, y);
    if d.report {
        st.send_mouse(&d.block_id, "release", button_name(d.button), None, p, mods);
        return;
    }
    st.with_term(&d.block_id, |t| t.select_release(Some(p)));
    // Selecting copies to the primary selection, as on Linux.
    st.copy_selection(&area.primary_clipboard());
    area.queue_draw();
}

fn on_key(
    state: &Rc<RefCell<State>>,
    area: &gtk::DrawingArea,
    ctl: &gtk::EventControllerKey,
    keyval: gdk::Key,
    keycode: u32,
    mods: gdk::ModifierType,
) -> glib::Propagation {
    let composing = !state.borrow().preedit.is_empty();

    // Shortcuts first, unless the input method is in the middle of a word.
    if !composing && let Some(sc) = keys::shortcut(keyval, mods) {
        if let keys::Shortcut::FontSize(_) | keys::Shortcut::FontReset = sc {
            let mut st = state.borrow_mut();
            let size = match sc {
                keys::Shortcut::FontSize(points) => st.metrics.font.size() + points * pango::SCALE,
                _ => st.base_font_size,
            };
            st.set_font_size(area, size);
            return glib::Propagation::Stop;
        }
        if let keys::Shortcut::RenameTab = sc {
            // The dialog takes focus too.
            let tabs = state.borrow().tabs.clone();
            tabs.rename_selected();
            return glib::Propagation::Stop;
        }
        if let keys::Shortcut::SessionMenu = sc {
            // Opening the menu moves focus, whose handlers need the state:
            // let go of it first.
            let button = state.borrow().sessions_button.clone();
            button.popup();
            return glib::Propagation::Stop;
        }
        let st = state.borrow();
        match sc {
            keys::Shortcut::Cmd(cmd) => st.send(cmd),
            keys::Shortcut::Paste => {
                if let Some(block_id) = st.focused_block() {
                    let tx = st.cmd.clone();
                    area.clipboard().read_text_async(None::<&gtk::gio::Cancellable>, move |res| {
                        if let Ok(Some(text)) = res {
                            let _ = tx.send(Cmd::Paste { block_id, text: text.to_string() });
                        }
                    });
                }
            }
            keys::Shortcut::Tab(n) => {
                if let Some(w) = st.view.as_ref().and_then(|v| v.windows.get(n.saturating_sub(1))) {
                    st.send(Cmd::SelectTab(w.window_id.clone()));
                }
            }
            keys::Shortcut::Copy => {
                st.copy_selection(&area.clipboard());
            }
            keys::Shortcut::ScrollPage(dir) => {
                if let Some(block) = st.focused_block() {
                    let rows = st.plan.placements.iter().find(|p| p.block_id == block).map_or(10, |p| p.rect.h as isize);
                    st.with_term(&block, |t| t.scroll(dir * rows.max(1)));
                    area.queue_draw();
                }
            }
            keys::Shortcut::FontSize(_) | keys::Shortcut::FontReset => unreachable!("handled above"),
            keys::Shortcut::SessionMenu | keys::Shortcut::RenameTab => unreachable!("handled above"),
            keys::Shortcut::LastTab => {
                if let Some(w) = st.view.as_ref().and_then(|v| v.windows.last()) {
                    st.send(Cmd::SelectTab(w.window_id.clone()));
                }
            }
        }
        return glib::Propagation::Stop;
    }

    // Give the input method the key; note any text it commits for it.
    let Some(event) = ctl.current_event() else { return glib::Propagation::Proceed };
    let im = state.borrow().im.clone();
    {
        let mut st = state.borrow_mut();
        st.in_key_event = true;
        st.committed = None;
    }
    let handled = im.filter_keypress(&event);
    let committed = {
        let mut st = state.borrow_mut();
        st.in_key_event = false;
        st.committed.take()
    };
    if handled && committed.is_none() {
        // The input method kept the key, such as while composing.
        return glib::Propagation::Stop;
    }

    // Typing returns a pane scrolled into history to the bottom.
    {
        let st = state.borrow();
        if let Some(block) = st.focused_block()
            && st.with_term(&block, |t| {
                let scrolled = !t.viewport_at_bottom();
                if scrolled {
                    t.scroll_to_bottom();
                }
                scrolled
            }) == Some(true)
        {
            area.queue_draw();
        }
    }

    let group = ctl.group();
    let key = keys::key_event(&area.display(), keyval, keycode, group, mods, committed);
    state.borrow().send(Cmd::Key(key));
    glib::Propagation::Stop
}

fn draw(st: &mut State, area: &gtk::DrawingArea, cr: &gtk::cairo::Context, _w: i32, _h: i32) {
    let focused = st.focused_block();
    let multi = st.plan.placements.len() > 1;
    let mut bg = paint::default_bg();
    // Paint the window background in the focused pane's color once known.
    paint::set_rgb(cr, bg);
    cr.paint().ok();

    let placements = st.plan.placements.clone();
    let mut spot = None;
    for p in &placements {
        let pane = st.panes.lock().unwrap().get(&p.block_id).cloned();
        let Some(pane) = pane else { continue };
        let mut ps = pane.lock().unwrap();
        let theme = ps.theme.clone();
        let Some(term) = ps.term.as_mut() else { continue };
        let rs = match st.renders.entry(p.block_id.clone()) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => match RenderState::new() {
                Ok(rs) => e.insert(rs),
                Err(_) => continue,
            },
        };
        if rs.update(term).is_err() {
            continue;
        }
        drop(ps);
        let is_focused = focused.as_deref() == Some(p.block_id.as_str());
        let args = paint::PaneArgs {
            rect: p.rect,
            pad: PAD,
            metrics: &st.metrics,
            focused: is_focused,
            window_focused: st.window_focused,
            preedit: is_focused.then_some(st.preedit.as_str()),
        };
        let (pal, cursor) = paint::pane(cr, rs, theme.as_ref(), &args);
        if is_focused {
            bg = pal.bg;
            spot = cursor;
        } else if multi {
            paint::dim(cr, &st.metrics, p.rect, PAD, pal.bg);
        }
    }
    paint::dividers(cr, &st.metrics, &st.plan, PAD, (0x80, 0x80, 0x80));
    let _ = bg;

    // Keep the input method's candidate window next to the cursor.
    if let Some(s) = spot {
        st.im.set_cursor_location(&gdk::Rectangle::new(s.x as i32, s.y as i32, s.w as i32, s.h as i32));
    }
    let _ = area;
}
