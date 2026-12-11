//! Thin safe wrapper over libghostty-vt, covering what a Rex client needs:
//! restoring a terminal from a snapshot, feeding it VT bytes, and reading it.

pub mod render;
pub mod snapshot;

#[allow(
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    dead_code,
    unsafe_op_in_unsafe_fn,
    clippy::all
)]
pub mod sys {
    include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
}

use std::ffi::c_void;
use std::fmt;
use std::ptr;

/// A libghostty-vt call failed with this result code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub sys::GhosttyResult);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "libghostty-vt error {}", self.0)
    }
}

impl std::error::Error for Error {}

fn check(r: sys::GhosttyResult) -> Result<(), Error> {
    if r == sys::GHOSTTY_SUCCESS { Ok(()) } else { Err(Error(r)) }
}

/// A terminal emulator instance.
pub struct Terminal {
    raw: sys::GhosttyTerminal,
    /// Click and drag state for selecting text, made on first use.
    gesture: sys::GhosttySelectionGesture,
    /// What the terminal's callbacks collected, boxed so the pointer the
    /// library holds stays put when the `Terminal` moves.
    effects: Box<Effects>,
}

/// Which clipboard a program wrote to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardTarget {
    /// The clipboard Ctrl+Shift+V pastes from.
    Standard,
    /// The primary selection, which middle click pastes.
    Primary,
}

/// Text a program asked to put on a clipboard (OSC 52 and the like).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardWrite {
    pub target: ClipboardTarget,
    pub text: String,
}

#[derive(Default)]
struct Effects {
    clipboard: Vec<ClipboardWrite>,
}

unsafe extern "C" fn on_clipboard_write(
    _terminal: sys::GhosttyTerminal,
    userdata: *mut c_void,
    write: *const sys::GhosttyClipboardWrite,
) {
    // SAFETY: userdata is the terminal's boxed Effects, set in `adopt`, and
    // `write` is valid for the duration of the call.
    let (effects, write) = unsafe { (&mut *(userdata as *mut Effects), &*write) };
    let contents: &[sys::GhosttyClipboardContent] = if write.contents.is_null() || write.contents_len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(write.contents, write.contents_len) }
    };
    let bytes = |s: &sys::GhosttyString| -> &[u8] {
        if s.ptr.is_null() { &[] } else { unsafe { std::slice::from_raw_parts(s.ptr, s.len) } }
    };
    // Prefer plain text; otherwise the first text representation.
    let text = contents
        .iter()
        .find(|c| bytes(&c.mime).starts_with(b"text/plain"))
        .or_else(|| contents.iter().find(|c| bytes(&c.mime).starts_with(b"text/")));
    let target = match write.location {
        sys::GHOSTTY_CLIPBOARD_LOCATION_STANDARD => Some(ClipboardTarget::Standard),
        sys::GHOSTTY_CLIPBOARD_LOCATION_PRIMARY | sys::GHOSTTY_CLIPBOARD_LOCATION_SELECTION => {
            Some(ClipboardTarget::Primary)
        }
        _ => None,
    };
    // A request to clear (no contents) is left alone: an empty clipboard
    // helps no one.
    let result = match (target, text) {
        (Some(target), Some(c)) => {
            let text = String::from_utf8_lossy(bytes(&c.data)).into_owned();
            effects.clipboard.push(ClipboardWrite { target, text });
            sys::GHOSTTY_CLIPBOARD_WRITE_RESULT_SUCCESS
        }
        _ => sys::GHOSTTY_CLIPBOARD_WRITE_RESULT_UNSUPPORTED,
    };
    if let Some(reply) = write.reply {
        let r = sys::GhosttyClipboardWriteReply {
            size: std::mem::size_of::<sys::GhosttyClipboardWriteReply>(),
            result,
            remember: false,
        };
        unsafe { reply(write, &r) };
    }
}

/// Where the pointer is, for selection gestures: the cell under it in the
/// viewport, and its position in pixels relative to the terminal's surface.
#[derive(Debug, Clone, Copy)]
pub struct Pointer {
    pub col: u16,
    pub row: u16,
    pub x: f64,
    pub y: f64,
}

/// The terminal's size on screen, for interpreting drags.
#[derive(Debug, Clone, Copy)]
pub struct Geometry {
    pub columns: u32,
    pub cell_width: u32,
    pub padding_left: u32,
    pub height: u32,
}

/// Owns a gesture event and frees it when dropped.
struct GestureEvent(sys::GhosttySelectionGestureEvent);

impl GestureEvent {
    fn new(ty: sys::GhosttySelectionGestureEventType) -> Result<Self, Error> {
        let mut ev = ptr::null_mut();
        check(unsafe { sys::ghostty_selection_gesture_event_new(ptr::null(), &mut ev, ty) })?;
        Ok(Self(ev))
    }

    fn set<T>(&self, opt: sys::GhosttySelectionGestureEventOption, value: &T) -> Result<(), Error> {
        check(unsafe { sys::ghostty_selection_gesture_event_set(self.0, opt, (value as *const T).cast()) })
    }
}

impl Drop for GestureEvent {
    fn drop(&mut self) {
        unsafe { sys::ghostty_selection_gesture_event_free(self.0) }
    }
}

// SAFETY: a GhosttyTerminal has no thread affinity; `Terminal` owns it
// exclusively and every method takes `&mut self` or `&self` without
// handing the pointer out, so moving it to another thread is sound.
unsafe impl Send for Terminal {}

impl Terminal {
    pub fn new(cols: u16, rows: u16) -> Result<Self, Error> {
        let mut raw = ptr::null_mut();
        check(unsafe { sys::ghostty_terminal_new(ptr::null(), &mut raw, cols, rows) })?;
        Ok(Self::adopt(raw))
    }

    /// Wrap a terminal the library made and hook up its callbacks.
    fn adopt(raw: sys::GhosttyTerminal) -> Self {
        let mut effects = Box::<Effects>::default();
        let userdata: *mut Effects = &mut *effects;
        let clipboard_write: sys::GhosttyTerminalClipboardWriteFn = Some(on_clipboard_write);
        unsafe {
            sys::ghostty_terminal_set(raw, sys::GHOSTTY_TERMINAL_OPT_USERDATA, userdata.cast_const().cast());
            sys::ghostty_terminal_set(
                raw,
                sys::GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE,
                clipboard_write.map_or(ptr::null(), |f| f as *const c_void),
            );
        }
        Self { raw, gesture: ptr::null_mut(), effects }
    }

    /// Clipboard writes programs made since the last call, oldest first.
    pub fn take_clipboard_writes(&mut self) -> Vec<ClipboardWrite> {
        std::mem::take(&mut self.effects.clipboard)
    }

    /// Restore a terminal from a complete snapshot. Returns the terminal and
    /// the number of bytes the snapshot occupied at the start of `bytes`.
    pub fn from_snapshot(bytes: &[u8]) -> Result<(Self, usize), Error> {
        let mut dec = ptr::null_mut();
        check(unsafe {
            sys::ghostty_snapshot_decoder_new_buf(ptr::null(), &mut dec, bytes.as_ptr(), bytes.len())
        })?;
        struct Decoder(sys::GhosttySnapshotDecoder);
        impl Drop for Decoder {
            fn drop(&mut self) {
                unsafe { sys::ghostty_snapshot_decoder_free(self.0) }
            }
        }
        let dec = Decoder(dec);

        let mut raw = ptr::null_mut();
        check(unsafe { sys::ghostty_snapshot_decoder_decode(dec.0, &mut raw) })?;
        let term = Self::adopt(raw);
        let mut consumed: usize = 0;
        check(unsafe {
            sys::ghostty_snapshot_decoder_get(
                dec.0,
                sys::GHOSTTY_SNAPSHOT_DECODER_DATA_SOURCE_OFFSET,
                (&mut consumed as *mut usize).cast(),
            )
        })?;
        Ok((term, consumed))
    }

    /// Feed bytes a program wrote to the terminal.
    pub fn write(&mut self, bytes: &[u8]) {
        unsafe { sys::ghostty_terminal_vt_write(self.raw, bytes.as_ptr(), bytes.len()) }
    }

    pub fn resize(&mut self, cols: u16, rows: u16, cell_w_px: u32, cell_h_px: u32) -> Result<(), Error> {
        check(unsafe { sys::ghostty_terminal_resize(self.raw, cols, rows, cell_w_px, cell_h_px) })
    }

    /// The screen and scrollback as plain text, trailing whitespace trimmed.
    pub fn plain_text(&self) -> Result<String, Error> {
        self.format(None, false)
    }

    fn format(&self, sel: Option<&sys::GhosttySelection>, unwrap: bool) -> Result<String, Error> {
        let mut fmt = ptr::null_mut();
        check(unsafe { sys::ghostty_formatter_terminal_new(ptr::null(), &mut fmt, self.raw) })?;
        struct Formatter(sys::GhosttyFormatter);
        impl Drop for Formatter {
            fn drop(&mut self) {
                unsafe { sys::ghostty_formatter_free(self.0) }
            }
        }
        let fmt = Formatter(fmt);
        let set = |opt, value: *const c_void| check(unsafe { sys::ghostty_formatter_set(fmt.0, opt, value) });

        let emit: sys::GhosttyFormatterFormat = sys::GHOSTTY_FORMATTER_FORMAT_PLAIN;
        set(sys::GHOSTTY_FORMATTER_OPT_EMIT, (&emit as *const sys::GhosttyFormatterFormat).cast())?;
        set(sys::GHOSTTY_FORMATTER_OPT_UNWRAP, (&unwrap as *const bool).cast())?;
        if let Some(sel) = sel {
            set(sys::GHOSTTY_FORMATTER_OPT_SELECTION, (sel as *const sys::GhosttySelection).cast())?;
        }

        unsafe extern "C" fn collect(userdata: *mut c_void, data: *const u8, len: usize) -> bool {
            let out = unsafe { &mut *(userdata as *mut Vec<u8>) };
            out.extend_from_slice(unsafe { std::slice::from_raw_parts(data, len) });
            true
        }
        let mut out: Vec<u8> = Vec::new();
        let writer = sys::GhosttyWriter {
            write: Some(collect),
            userdata: (&mut out as *mut Vec<u8>).cast(),
        };
        check(unsafe { sys::ghostty_formatter_format(fmt.0, writer) })?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Whether a mode is set. `ansi` selects ANSI modes (`CSI n h`) rather
    /// than DEC private modes (`CSI ? n h`).
    pub fn mode(&self, value: u16, ansi: bool) -> bool {
        let mut q = sys::GhosttyTerminalModeConfig { mode: (value & 0x7fff) | ((ansi as u16) << 15), value: false };
        let r = unsafe {
            sys::ghostty_terminal_get(self.raw, sys::GHOSTTY_TERMINAL_DATA_MODE, (&mut q as *mut sys::GhosttyTerminalModeConfig).cast())
        };
        r == sys::GHOSTTY_SUCCESS && q.value
    }

    fn get<T>(&self, data: sys::GhosttyTerminalData, out: &mut T) -> bool {
        unsafe { sys::ghostty_terminal_get(self.raw, data, (out as *mut T).cast()) == sys::GHOSTTY_SUCCESS }
    }

    /// Scroll the viewport by `rows` (negative is up, into history).
    pub fn scroll(&mut self, rows: isize) {
        let b = sys::GhosttyTerminalScrollViewport {
            tag: sys::GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA,
            value: sys::GhosttyTerminalScrollViewportValue { delta: rows },
        };
        unsafe { sys::ghostty_terminal_scroll_viewport(self.raw, b) };
    }

    /// Follow the active area again after scrolling into history.
    pub fn scroll_to_bottom(&mut self) {
        let b = sys::GhosttyTerminalScrollViewport {
            tag: sys::GHOSTTY_TERMINAL_SCROLL_VIEWPORT_BOTTOM,
            value: sys::GhosttyTerminalScrollViewportValue { delta: 0 },
        };
        unsafe { sys::ghostty_terminal_scroll_viewport(self.raw, b) };
    }

    /// False while the viewport shows history instead of the active area.
    pub fn viewport_at_bottom(&self) -> bool {
        let mut v = true;
        self.get(sys::GHOSTTY_TERMINAL_DATA_VIEWPORT_ACTIVE, &mut v);
        v
    }

    /// Whether a program asked for mouse events.
    pub fn mouse_tracking(&self) -> bool {
        let mut v = false;
        self.get(sys::GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING, &mut v);
        v
    }

    pub fn alternate_screen(&self) -> bool {
        let mut v: sys::GhosttyTerminalScreen = sys::GHOSTTY_TERMINAL_SCREEN_PRIMARY;
        self.get(sys::GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN, &mut v);
        v == sys::GHOSTTY_TERMINAL_SCREEN_ALTERNATE
    }

    /// The title programs set with OSC 0 or 2; empty if none.
    pub fn title(&self) -> String {
        let mut s: sys::GhosttyString = unsafe { std::mem::zeroed() };
        if !self.get(sys::GHOSTTY_TERMINAL_DATA_TITLE, &mut s) || s.ptr.is_null() || s.len == 0 {
            return String::new();
        }
        let bytes = unsafe { std::slice::from_raw_parts(s.ptr, s.len) };
        String::from_utf8_lossy(bytes).into_owned()
    }

    fn grid_ref(&self, col: u16, row: u16) -> Option<sys::GhosttyGridRef> {
        let point = sys::GhosttyPoint {
            tag: sys::GHOSTTY_POINT_TAG_VIEWPORT,
            value: sys::GhosttyPointValue { coordinate: sys::GhosttyPointCoordinate { x: col, y: row as u32 } },
        };
        let mut r: sys::GhosttyGridRef = unsafe { std::mem::zeroed() };
        (unsafe { sys::ghostty_terminal_grid_ref(self.raw, point, &mut r) } == sys::GHOSTTY_SUCCESS).then_some(r)
    }

    fn gesture(&mut self) -> Result<sys::GhosttySelectionGesture, Error> {
        if self.gesture.is_null() {
            check(unsafe { sys::ghostty_selection_gesture_new(ptr::null(), &mut self.gesture) })?;
        }
        Ok(self.gesture)
    }

    /// Apply a gesture event; install the selection it produces, if any.
    fn apply(&mut self, ev: &GestureEvent) -> Result<(), Error> {
        let g = self.gesture()?;
        let mut sel: sys::GhosttySelection = unsafe { std::mem::zeroed() };
        match unsafe { sys::ghostty_selection_gesture_event(g, self.raw, ev.0, &mut sel) } {
            sys::GHOSTTY_SUCCESS => self.set_selection(Some(&sel)),
            sys::GHOSTTY_NO_VALUE => Ok(()),
            r => Err(Error(r)),
        }
    }

    fn set_selection(&mut self, sel: Option<&sys::GhosttySelection>) -> Result<(), Error> {
        let p: *const sys::GhosttySelection = sel.map_or(ptr::null(), |s| s as *const _);
        check(unsafe { sys::ghostty_terminal_set(self.raw, sys::GHOSTTY_TERMINAL_OPT_SELECTION, p.cast()) })
    }

    /// A button press that starts selecting. Clicks less than
    /// `repeat_interval_ns` apart count as double and triple clicks, which
    /// select words and lines. A plain click clears the selection.
    pub fn select_press(&mut self, at: Pointer, time_ns: u64, repeat_interval_ns: u64, repeat_distance: f64) -> Result<(), Error> {
        let Some(r) = self.grid_ref(at.col, at.row) else { return Ok(()) };
        let ev = GestureEvent::new(sys::GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_PRESS)?;
        ev.set(sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF, &r)?;
        ev.set(sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_POSITION, &sys::GhosttySurfacePosition { x: at.x, y: at.y })?;
        ev.set(sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_TIME_NS, &time_ns)?;
        ev.set(sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REPEAT_INTERVAL_NS, &repeat_interval_ns)?;
        ev.set(sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REPEAT_DISTANCE, &repeat_distance)?;
        self.set_selection(None)?;
        self.apply(&ev)
    }

    /// The pointer moved with the button held. `rectangle` selects a block.
    pub fn select_drag(&mut self, at: Pointer, geometry: Geometry, rectangle: bool) -> Result<(), Error> {
        let Some(r) = self.grid_ref(at.col, at.row) else { return Ok(()) };
        let ev = GestureEvent::new(sys::GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_DRAG)?;
        ev.set(sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF, &r)?;
        ev.set(sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_POSITION, &sys::GhosttySurfacePosition { x: at.x, y: at.y })?;
        let g = sys::GhosttySelectionGestureGeometry {
            columns: geometry.columns.max(1),
            cell_width: geometry.cell_width.max(1),
            padding_left: geometry.padding_left,
            screen_height: geometry.height.max(1),
        };
        ev.set(sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_GEOMETRY, &g)?;
        ev.set(sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_RECTANGLE, &rectangle)?;
        self.apply(&ev)
    }

    /// The button came up.
    pub fn select_release(&mut self, at: Option<Pointer>) -> Result<(), Error> {
        let ev = GestureEvent::new(sys::GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_RELEASE)?;
        if let Some(r) = at.and_then(|p| self.grid_ref(p.col, p.row)) {
            ev.set(sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF, &r)?;
        }
        self.apply(&ev)
    }

    pub fn clear_selection(&mut self) {
        let _ = self.set_selection(None);
    }

    /// The selected text the way Ghostty copies it: wrapped lines joined,
    /// trailing spaces trimmed. None without a selection.
    pub fn selection_text(&self) -> Option<String> {
        let mut sel: sys::GhosttySelection = unsafe { std::mem::zeroed() };
        if !self.get(sys::GHOSTTY_TERMINAL_DATA_SELECTION, &mut sel) {
            return None;
        }
        self.format(Some(&sel), true).ok()
    }

    pub fn as_raw(&self) -> sys::GhosttyTerminal {
        self.raw
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        unsafe {
            sys::ghostty_selection_gesture_free(self.gesture, self.raw);
            sys::ghostty_terminal_free(self.raw);
        }
    }
}
