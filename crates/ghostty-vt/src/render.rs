//! Reading a terminal's visible cells for drawing.

use std::ptr;

use crate::{Error, Terminal, check, sys};

/// Style flag bits (`GHOSTTY_STYLE_FLAG_*`; bindgen can't see the macros).
pub mod flags {
    pub const BOLD: u16 = 1 << 0;
    pub const ITALIC: u16 = 1 << 1;
    pub const FAINT: u16 = 1 << 2;
    pub const BLINK: u16 = 1 << 3;
    pub const INVERSE: u16 = 1 << 4;
    pub const INVISIBLE: u16 = 1 << 5;
    pub const STRIKETHROUGH: u16 = 1 << 6;
    pub const OVERLINE: u16 = 1 << 7;
    pub const UNDERLINE_SHIFT: u16 = 8;
    pub const UNDERLINE_MASK: u16 = 0x7 << UNDERLINE_SHIFT;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Color {
    /// The terminal's default color for this slot.
    Default,
    Palette(u8),
    Rgb(u8, u8, u8),
}

impl Color {
    fn from_sys(c: &sys::GhosttyStyleColor) -> Self {
        match c.tag as sys::GhosttyStyleColorTag {
            sys::GHOSTTY_STYLE_COLOR_PALETTE => Color::Palette(unsafe { c.value.palette }),
            sys::GHOSTTY_STYLE_COLOR_RGB => {
                let rgb = unsafe { c.value.rgb };
                Color::Rgb(rgb.r, rgb.g, rgb.b)
            }
            _ => Color::Default,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub flags: u16,
}

impl Style {
    pub const DEFAULT: Style = Style { fg: Color::Default, bg: Color::Default, flags: 0 };

    pub fn has(&self, flag: u16) -> bool {
        self.flags & flag != 0
    }

    /// The SGR underline kind: 0 none, 1 single, 2 double, 3 curly, ...
    pub fn underline(&self) -> u16 {
        (self.flags & flags::UNDERLINE_MASK) >> flags::UNDERLINE_SHIFT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Width {
    Narrow,
    /// A double-width character; the next cell is its spacer tail.
    Wide,
    /// The second half of a wide character. Draw nothing here.
    SpacerTail,
    /// Padding at the end of a row before a wide character that wrapped.
    SpacerHead,
}

pub struct Cell<'a> {
    /// The grapheme cluster as UTF-8; empty for a blank cell.
    pub text: &'a str,
    pub width: Width,
    pub style: Style,
    /// Inside the terminal's selection.
    pub selected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Bar,
    Block,
    Underline,
    BlockHollow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub x: u16,
    pub y: u16,
    pub shape: CursorShape,
    pub blinking: bool,
}

pub type Rgb = (u8, u8, u8);

#[derive(Debug, Clone)]
pub struct Colors {
    pub background: Rgb,
    pub foreground: Rgb,
    pub cursor: Option<Rgb>,
    pub palette: [Rgb; 256],
}

/// A frame's worth of terminal state, reusable across frames.
pub struct RenderState {
    state: sys::GhosttyRenderState,
    rows: sys::GhosttyRenderStateRowIterator,
    cells: sys::GhosttyRenderStateRowCells,
    text: Vec<u8>,
}

// SAFETY: like Terminal, these handles have no thread affinity and are
// owned exclusively.
unsafe impl Send for RenderState {}

impl RenderState {
    pub fn new() -> Result<Self, Error> {
        let mut state = ptr::null_mut();
        check(unsafe { sys::ghostty_render_state_new(ptr::null(), &mut state) })?;
        let mut rows = ptr::null_mut();
        let mut cells = ptr::null_mut();
        let made = check(unsafe { sys::ghostty_render_state_row_iterator_new(ptr::null(), &mut rows) })
            .and_then(|_| check(unsafe { sys::ghostty_render_state_row_cells_new(ptr::null(), &mut cells) }));
        let me = Self { state, rows, cells, text: vec![0; 64] };
        made.map(|_| me)
    }

    /// Capture the terminal's current state. This consumes the terminal's
    /// dirty flags, hence `&mut`.
    pub fn update(&mut self, term: &mut Terminal) -> Result<(), Error> {
        check(unsafe { sys::ghostty_render_state_update(self.state, term.as_raw()) })
    }

    fn get<T>(&self, data: sys::GhosttyRenderStateData, out: &mut T) -> sys::GhosttyResult {
        unsafe { sys::ghostty_render_state_get(self.state, data, (out as *mut T).cast()) }
    }

    pub fn size(&self) -> (u16, u16) {
        let (mut cols, mut rows) = (0u16, 0u16);
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_COLS, &mut cols);
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_ROWS, &mut rows);
        (cols, rows)
    }

    /// The terminal's current default colors and palette, including changes
    /// programs made with OSC sequences.
    pub fn colors(&self) -> Colors {
        let mut c: sys::GhosttyRenderStateColors = unsafe { std::mem::zeroed() };
        c.size = std::mem::size_of::<sys::GhosttyRenderStateColors>();
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_COLORS, &mut c);
        let rgb = |x: sys::GhosttyColorRgb| (x.r, x.g, x.b);
        Colors {
            background: rgb(c.background),
            foreground: rgb(c.foreground),
            cursor: c.cursor_has_value.then(|| rgb(c.cursor)),
            palette: std::array::from_fn(|i| rgb(c.palette[i])),
        }
    }

    /// The cursor, if it is visible in the viewport.
    pub fn cursor(&self) -> Option<Cursor> {
        let mut c: sys::GhosttyRenderStateCursor = unsafe { std::mem::zeroed() };
        c.size = std::mem::size_of::<sys::GhosttyRenderStateCursor>();
        if self.get(sys::GHOSTTY_RENDER_STATE_DATA_CURSOR, &mut c) != sys::GHOSTTY_SUCCESS {
            return None;
        }
        if !c.visible || !c.viewport_has_value {
            return None;
        }
        let shape = match c.visual_style {
            sys::GHOSTTY_CURSOR_STYLE_BAR => CursorShape::Bar,
            sys::GHOSTTY_CURSOR_STYLE_UNDERLINE => CursorShape::Underline,
            sys::GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW => CursorShape::BlockHollow,
            _ => CursorShape::Block,
        };
        // On the tail of a wide character, point at its head.
        let x = if c.wide_tail { c.viewport_x.saturating_sub(1) } else { c.viewport_x };
        Some(Cursor { x, y: c.viewport_y, shape, blinking: c.blinking })
    }

    /// Visit every cell of the viewport, row by row.
    pub fn for_each_cell(&mut self, mut f: impl FnMut(u16, u16, &Cell<'_>)) -> Result<(), Error> {
        let mut rows = self.rows;
        check(self.get(sys::GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, &mut rows))?;
        let mut y: u16 = 0;
        while unsafe { sys::ghostty_render_state_row_iterator_next(rows) } {
            let mut cells = self.cells;
            check(unsafe {
                sys::ghostty_render_state_row_get(rows, sys::GHOSTTY_RENDER_STATE_ROW_DATA_CELLS, (&mut cells as *mut sys::GhosttyRenderStateRowCells).cast())
            })?;
            let mut sel = sys::GhosttyRenderStateRowSelection {
                size: std::mem::size_of::<sys::GhosttyRenderStateRowSelection>(),
                start_x: 0,
                end_x: 0,
            };
            let selected = unsafe {
                sys::ghostty_render_state_row_get(rows, sys::GHOSTTY_RENDER_STATE_ROW_DATA_SELECTION, (&mut sel as *mut sys::GhosttyRenderStateRowSelection).cast())
            } == sys::GHOSTTY_SUCCESS;
            let in_sel = |x: u16| selected && x >= sel.start_x && x <= sel.end_x;
            let mut x: u16 = 0;
            while unsafe { sys::ghostty_render_state_row_cells_next(cells) } {
                let width = cell_width(cells);
                let mut style = Style::DEFAULT;
                let mut has_styling = false;
                cells_get(cells, sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_HAS_STYLING, &mut has_styling);
                if has_styling {
                    let mut s: sys::GhosttyStyle = unsafe { std::mem::zeroed() };
                    if cells_get(cells, sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE, &mut s) == sys::GHOSTTY_SUCCESS {
                        style = Style { fg: Color::from_sys(&s.fg_color), bg: Color::from_sys(&s.bg_color), flags: s.flags };
                    }
                }
                let len = if matches!(width, Width::SpacerTail | Width::SpacerHead) { 0 } else { self.read_text(cells) };
                let text = std::str::from_utf8(&self.text[..len]).unwrap_or("\u{fffd}");
                f(x, y, &Cell { text, width, style, selected: in_sel(x) });
                x += 1;
            }
            y += 1;
        }
        Ok(())
    }

    fn read_text(&mut self, cells: sys::GhosttyRenderStateRowCells) -> usize {
        loop {
            let mut buf = sys::GhosttyBuffer { ptr: self.text.as_mut_ptr(), cap: self.text.len(), len: 0 };
            match cells_get(cells, sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8, &mut buf) {
                sys::GHOSTTY_SUCCESS => return buf.len,
                sys::GHOSTTY_OUT_OF_SPACE if buf.len > self.text.len() => self.text.resize(buf.len, 0),
                _ => return 0,
            }
        }
    }
}

fn cells_get<T>(cells: sys::GhosttyRenderStateRowCells, data: sys::GhosttyRenderStateRowCellsData, out: &mut T) -> sys::GhosttyResult {
    unsafe { sys::ghostty_render_state_row_cells_get(cells, data, (out as *mut T).cast()) }
}

fn cell_width(cells: sys::GhosttyRenderStateRowCells) -> Width {
    let mut raw: sys::GhosttyCell = 0;
    if cells_get(cells, sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW, &mut raw) != sys::GHOSTTY_SUCCESS {
        return Width::Narrow;
    }
    let mut wide: sys::GhosttyCellWide = sys::GHOSTTY_CELL_WIDE_NARROW;
    unsafe { sys::ghostty_cell_get(raw, sys::GHOSTTY_CELL_DATA_WIDE, (&mut wide as *mut sys::GhosttyCellWide).cast()) };
    match wide {
        sys::GHOSTTY_CELL_WIDE_WIDE => Width::Wide,
        sys::GHOSTTY_CELL_WIDE_SPACER_TAIL => Width::SpacerTail,
        sys::GHOSTTY_CELL_WIDE_SPACER_HEAD => Width::SpacerHead,
        _ => Width::Narrow,
    }
}

impl Drop for RenderState {
    fn drop(&mut self) {
        unsafe {
            sys::ghostty_render_state_row_cells_free(self.cells);
            sys::ghostty_render_state_row_iterator_free(self.rows);
            sys::ghostty_render_state_free(self.state);
        }
    }
}
