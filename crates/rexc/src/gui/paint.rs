//! Draw terminal panes with Cairo and Pango.

use ghostty_vt::render::{Color, Colors, CursorShape, RenderState, Rgb, Style, Width, flags};
use gtk::{cairo, pango};
use rex_proto::apc::RexMessage;

use crate::layout::{Line, Plan, Rect};

/// Fallback default colors before Rex sends a theme.
pub const DEFAULT_BG: Rgb = (0x28, 0x2c, 0x34);
pub const DEFAULT_FG: Rgb = (0xff, 0xff, 0xff);
/// How much unfocused panes are dimmed when a window has several.
const UNFOCUSED_DIM: f64 = 0.3;

#[derive(Clone)]
pub struct Metrics {
    pub font: pango::FontDescription,
    pub cell_w: f64,
    pub cell_h: f64,
    pub baseline: f64,
}

impl Metrics {
    pub fn new(ctx: &pango::Context, font: pango::FontDescription) -> Self {
        let layout = pango::Layout::new(ctx);
        layout.set_font_description(Some(&font));
        layout.set_text("M");
        let (_, logical) = layout.pixel_extents();
        let m = ctx.metrics(Some(&font), None);
        let digit = (m.approximate_digit_width() as f64 / pango::SCALE as f64).ceil();
        let cell_w = digit.max(logical.width() as f64).max(1.0);
        let cell_h = (logical.height() as f64).ceil().max(1.0);
        let baseline = layout.baseline() as f64 / pango::SCALE as f64;
        Self { font, cell_w, cell_h, baseline }
    }

    pub fn px(&self, r: Rect, pad: (f64, f64)) -> (f64, f64, f64, f64) {
        (pad.0 + r.x as f64 * self.cell_w, pad.1 + r.y as f64 * self.cell_h, r.w as f64 * self.cell_w, r.h as f64 * self.cell_h)
    }
}

/// The colors a pane is drawn with: the terminal's palette, with Rex's theme
/// for this block applied on top.
pub struct Palette {
    pub bg: Rgb,
    pub fg: Rgb,
    pub cursor: Rgb,
    pub table: [Rgb; 256],
}

impl Palette {
    pub fn new(colors: &Colors, theme: Option<&RexMessage>) -> Self {
        let mut p = Palette {
            bg: DEFAULT_BG,
            fg: DEFAULT_FG,
            cursor: colors.cursor.unwrap_or(DEFAULT_FG),
            table: colors.palette,
        };
        if let Some(RexMessage::Theme { foreground, background, cursor, palette, .. }) = theme {
            if let Some(c) = background.as_deref().and_then(hex) {
                p.bg = c;
            }
            if let Some(c) = foreground.as_deref().and_then(hex) {
                p.fg = c;
                if colors.cursor.is_none() {
                    p.cursor = c;
                }
            }
            if let Some(c) = cursor.as_deref().and_then(hex) {
                p.cursor = c;
            }
            for entry in palette {
                if let Some((i, c)) = entry.split_once('=')
                    && let (Ok(i), Some(c)) = (i.trim().parse::<u8>(), hex(c))
                {
                    p.table[i as usize] = c;
                }
            }
        }
        p
    }

    fn resolve(&self, c: Color, default: Rgb) -> Rgb {
        match c {
            Color::Default => default,
            Color::Palette(i) => self.table[i as usize],
            Color::Rgb(r, g, b) => (r, g, b),
        }
    }

    /// Foreground and background after inverse video.
    fn colors_of(&self, s: &Style) -> (Rgb, Rgb) {
        let fg = self.resolve(s.fg, self.fg);
        let bg = self.resolve(s.bg, self.bg);
        if s.has(flags::INVERSE) { (bg, fg) } else { (fg, bg) }
    }
}

fn hex(s: &str) -> Option<Rgb> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(s, 16).ok()?;
    Some(((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

pub fn set_rgb(cr: &cairo::Context, c: Rgb) {
    cr.set_source_rgb(c.0 as f64 / 255.0, c.1 as f64 / 255.0, c.2 as f64 / 255.0);
}

struct CellOut {
    text: String,
    width: Width,
    style: Style,
}

/// Where the pane's cursor is, in pixels, for the input method's popup.
pub struct CursorSpot {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

pub struct PaneArgs<'a> {
    pub rect: Rect,
    pub pad: (f64, f64),
    pub metrics: &'a Metrics,
    pub focused: bool,
    pub window_focused: bool,
    pub preedit: Option<&'a str>,
}

/// Draw one pane. Returns its palette (for borders) and, for the focused
/// pane, the cursor's position.
pub fn pane(cr: &cairo::Context, rs: &mut RenderState, theme: Option<&RexMessage>, a: &PaneArgs<'_>) -> (Palette, Option<CursorSpot>) {
    let m = a.metrics;
    let pal = Palette::new(&rs.colors(), theme);
    let (px, py, pw, ph) = m.px(a.rect, a.pad);
    cr.save().ok();
    cr.rectangle(px, py, pw, ph);
    cr.clip();
    set_rgb(cr, pal.bg);
    cr.paint().ok();

    // Collect the visible rows first; Pango runs are built per row.
    let mut rows: Vec<Vec<CellOut>> = Vec::new();
    let _ = rs.for_each_cell(|x, y, cell| {
        if y >= a.rect.h || x >= a.rect.w {
            return;
        }
        let y = y as usize;
        if rows.len() <= y {
            rows.resize_with(y + 1, Vec::new);
        }
        // Selected cells draw inverted, as in Ghostty by default.
        let mut style = cell.style;
        if cell.selected {
            style.flags ^= flags::INVERSE;
        }
        rows[y].push(CellOut { text: cell.text.to_owned(), width: cell.width, style });
    });

    let layout = pangocairo::functions::create_layout(cr);
    for (y, row) in rows.iter().enumerate() {
        let top = py + y as f64 * m.cell_h;
        // Backgrounds.
        for (x, c) in row.iter().enumerate() {
            let (_, bg) = pal.colors_of(&c.style);
            if bg != pal.bg {
                let w = if c.width == Width::Wide { 2.0 } else { 1.0 };
                set_rgb(cr, bg);
                cr.rectangle(px + x as f64 * m.cell_w, top, m.cell_w * w, m.cell_h);
                cr.fill().ok();
            }
        }
        // Text, in runs of plain ASCII that share a style.
        let mut x = 0;
        while x < row.len() {
            let c = &row[x];
            if matches!(c.width, Width::SpacerTail | Width::SpacerHead) || c.text.is_empty() || c.text == " " {
                x += 1;
                continue;
            }
            let simple = |c: &CellOut| c.width == Width::Narrow && c.text.len() == 1;
            let mut text = c.text.clone();
            let mut end = x + 1;
            if simple(c) {
                while end < row.len()
                    && row[end].style == c.style
                    && (simple(&row[end]) || row[end].text.is_empty())
                {
                    text.push_str(if row[end].text.is_empty() { " " } else { &row[end].text });
                    end += 1;
                }
            }
            draw_text(cr, &layout, m, &pal, &c.style, &text, px + x as f64 * m.cell_w, top, c.width == Width::Wide);
            x = end;
        }
    }

    // Cursor and preedit, for the focused pane only.
    let mut spot = None;
    if a.focused
        && let Some(cur) = rs.cursor()
        && cur.x < a.rect.w
        && cur.y < a.rect.h
    {
        let cx = px + cur.x as f64 * m.cell_w;
        let cy = py + cur.y as f64 * m.cell_h;
        let under = rows.get(cur.y as usize).and_then(|r| r.get(cur.x as usize));
        let wide = under.is_some_and(|c| c.width == Width::Wide);
        let cw = if wide { m.cell_w * 2.0 } else { m.cell_w };
        spot = Some(CursorSpot { x: cx, y: cy, w: cw, h: m.cell_h });

        if let Some(pre) = a.preedit.filter(|p| !p.is_empty()) {
            preedit(cr, &layout, m, &pal, pre, cx, cy);
        } else {
            set_rgb(cr, pal.cursor);
            match (a.window_focused, cur.shape) {
                (false, _) | (true, CursorShape::BlockHollow) => {
                    cr.set_line_width(1.0);
                    cr.rectangle(cx + 0.5, cy + 0.5, cw - 1.0, m.cell_h - 1.0);
                    cr.stroke().ok();
                }
                (true, CursorShape::Block) => {
                    cr.rectangle(cx, cy, cw, m.cell_h);
                    cr.fill().ok();
                    if let Some(c) = under.filter(|c| !c.text.is_empty()) {
                        let inv = Style { fg: Color::Rgb(pal.bg.0, pal.bg.1, pal.bg.2), bg: Color::Default, flags: c.style.flags & !flags::INVERSE };
                        draw_text(cr, &layout, m, &pal, &inv, &c.text, cx, cy, wide);
                    }
                }
                (true, CursorShape::Bar) => {
                    cr.rectangle(cx, cy, 2.0, m.cell_h);
                    cr.fill().ok();
                }
                (true, CursorShape::Underline) => {
                    cr.rectangle(cx, cy + m.cell_h - 2.0, cw, 2.0);
                    cr.fill().ok();
                }
            }
        }
    }
    cr.restore().ok();
    (pal, spot)
}

#[allow(clippy::too_many_arguments)]
fn draw_text(cr: &cairo::Context, layout: &pango::Layout, m: &Metrics, pal: &Palette, s: &Style, text: &str, x: f64, y: f64, wide: bool) {
    if s.has(flags::INVISIBLE) {
        return;
    }
    let (fg, _) = pal.colors_of(s);
    let mut font = m.font.clone();
    if s.has(flags::BOLD) {
        font.set_weight(pango::Weight::Bold);
    }
    if s.has(flags::ITALIC) {
        font.set_style(pango::Style::Italic);
    }
    layout.set_font_description(Some(&font));
    layout.set_text(text);
    layout.set_attributes(None);
    // A run of narrow characters keeps the grid: cell widths are rounded up
    // to whole pixels, so stretch each character's advance to one cell.
    let n = text.chars().count();
    if n > 1 && !wide {
        let (_, logical) = layout.extents();
        let natural = logical.width() as f64 / n as f64;
        let extra = (m.cell_w * pango::SCALE as f64 - natural).round() as i32;
        if extra != 0 {
            let attrs = pango::AttrList::new();
            attrs.insert(pango::AttrInt::new_letter_spacing(extra));
            layout.set_attributes(Some(&attrs));
        }
    }
    let alpha = if s.has(flags::FAINT) { 0.5 } else { 1.0 };
    cr.set_source_rgba(fg.0 as f64 / 255.0, fg.1 as f64 / 255.0, fg.2 as f64 / 255.0, alpha);

    // Center a single wide or fallback glyph in the cells it owns, so a font
    // with different metrics doesn't push it off the grid.
    let cells = if wide { 2.0 } else { text.chars().count() as f64 };
    let (_, logical) = layout.pixel_extents();
    let dx = if text.len() > 1 && text.chars().count() == 1 {
        ((cells * m.cell_w - logical.width() as f64) / 2.0).max(0.0)
    } else {
        0.0
    };
    let base = layout.baseline() as f64 / pango::SCALE as f64;
    cr.move_to(x + dx, y + m.baseline - base);
    pangocairo::functions::show_layout(cr, layout);

    let width = cells * m.cell_w;
    if s.underline() != 0 {
        cr.rectangle(x, y + m.baseline + 1.0, width, 1.0);
        cr.fill().ok();
    }
    if s.has(flags::STRIKETHROUGH) {
        cr.rectangle(x, y + m.cell_h / 2.0, width, 1.0);
        cr.fill().ok();
    }
    if s.has(flags::OVERLINE) {
        cr.rectangle(x, y, width, 1.0);
        cr.fill().ok();
    }
}

/// Input method composition text, drawn over the cursor and underlined.
fn preedit(cr: &cairo::Context, layout: &pango::Layout, m: &Metrics, pal: &Palette, text: &str, x: f64, y: f64) {
    layout.set_font_description(Some(&m.font));
    layout.set_text(text);
    layout.set_attributes(None);
    let (_, logical) = layout.pixel_extents();
    set_rgb(cr, pal.bg);
    cr.rectangle(x, y, logical.width() as f64, m.cell_h);
    cr.fill().ok();
    set_rgb(cr, pal.fg);
    cr.move_to(x, y + m.baseline - layout.baseline() as f64 / pango::SCALE as f64);
    pangocairo::functions::show_layout(cr, layout);
    cr.rectangle(x, y + m.cell_h - 1.0, logical.width() as f64, 1.0);
    cr.fill().ok();
}

/// Dim a pane that doesn't have focus, as Ghostty does with splits.
pub fn dim(cr: &cairo::Context, m: &Metrics, rect: Rect, pad: (f64, f64), bg: Rgb) {
    let (x, y, w, h) = m.px(rect, pad);
    cr.set_source_rgba(bg.0 as f64 / 255.0, bg.1 as f64 / 255.0, bg.2 as f64 / 255.0, UNFOCUSED_DIM);
    cr.rectangle(x, y, w, h);
    cr.fill().ok();
}

/// Split dividers: a one-pixel line through the middle of each separator
/// cell. Floating frames get a rectangle.
pub fn dividers(cr: &cairo::Context, m: &Metrics, plan: &Plan, pad: (f64, f64), color: Rgb) {
    cr.set_source_rgba(color.0 as f64 / 255.0, color.1 as f64 / 255.0, color.2 as f64 / 255.0, 0.35);
    cr.set_line_width(1.0);
    for line in &plan.lines {
        match *line {
            Line::Vertical { x, y, len } => {
                let px = (pad.0 + (x as f64 + 0.5) * m.cell_w).floor() + 0.5;
                cr.move_to(px, pad.1 + y as f64 * m.cell_h);
                cr.line_to(px, pad.1 + (y + len) as f64 * m.cell_h);
            }
            Line::Horizontal { x, y, len } => {
                let py = (pad.1 + (y as f64 + 0.5) * m.cell_h).floor() + 0.5;
                cr.move_to(pad.0 + x as f64 * m.cell_w, py);
                cr.line_to(pad.0 + (x + len) as f64 * m.cell_w, py);
            }
        }
    }
    cr.stroke().ok();
    for f in &plan.frames {
        let (x, y, w, h) = m.px(f.rect, pad);
        cr.rectangle(x + m.cell_w / 2.0, y + m.cell_h / 2.0, w - m.cell_w, h - m.cell_h);
    }
    cr.stroke().ok();
}

pub fn default_bg() -> Rgb {
    DEFAULT_BG
}
