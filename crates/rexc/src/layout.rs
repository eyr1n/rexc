//! Turn a window's layers into cell rectangles on the host terminal.
//!
//! The server describes every node with `[x, y, w, h]` fractions of the
//! window. Each fraction edge is rounded to a cell column or row, and a
//! one-cell separator is taken from the leading edge of the `after` side of
//! every split, as tmux draws pane borders.

use rex_proto::types::{LayoutNode, Window};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Rect {
    pub fn right(&self) -> u16 {
        self.x + self.w
    }
    pub fn bottom(&self) -> u16 {
        self.y + self.h
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub block_id: String,
    /// Where the block's content goes. May be empty if the window is tiny.
    pub rect: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    /// A vertical line at column `x` from row `y` for `len` rows.
    Vertical { x: u16, y: u16, len: u16 },
    /// A horizontal line at row `y` from column `x` for `len` columns.
    Horizontal { x: u16, y: u16, len: u16 },
}

/// A floating layer's frame, drawn around its blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub rect: Rect,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Back to front: later placements draw over earlier ones.
    pub placements: Vec<Placement>,
    pub lines: Vec<Line>,
    pub frames: Vec<Frame>,
}

impl Plan {
    pub fn rect_of(&self, block_id: &str) -> Option<Rect> {
        self.placements.iter().rev().find(|p| p.block_id == block_id).map(|p| p.rect)
    }
}

/// Lay out `window` in `area`.
pub fn plan(window: &Window, area: Rect) -> Plan {
    let mut plan = Plan::default();
    let mut map = Mapper { area };

    for (i, layer) in window.layers.iter().enumerate() {
        let tiled = i == 0 || layer.kind == "tiled";
        if layer.state.as_deref() == Some("minimized") {
            continue;
        }
        let Some(root) = &layer.layout else { continue };
        if tiled {
            if let Some(zoomed) = &window.tiled_zoomed_block_id {
                plan.placements.push(Placement { block_id: zoomed.clone(), rect: area });
                continue;
            }
            let origin = map.rect(root.rect);
            walk(root, origin, &mut map, &mut plan);
        } else {
            // A floating layer sits inside a frame one cell larger on every side.
            let outer = map.rect(layer.bounds.unwrap_or(root.rect));
            plan.frames.push(Frame { rect: outer });
            let inner = shrink(outer);
            map = Mapper { area };
            let origin = map.rect(root.rect);
            let before = plan.placements.len();
            walk(root, origin, &mut map, &mut plan);
            for p in &mut plan.placements[before..] {
                p.rect = intersect(p.rect, inner);
            }
        }
    }

    if let Some(zoomed) = &window.zoomed_block_id
        && window.tiled_zoomed_block_id.as_ref() != Some(zoomed)
    {
        plan.placements.push(Placement { block_id: zoomed.clone(), rect: area });
    }
    plan
}

struct Mapper {
    area: Rect,
}

impl Mapper {
    fn col(&self, f: f64) -> u16 {
        self.area.x + (f.clamp(0.0, 1.0) * self.area.w as f64).round() as u16
    }
    fn row(&self, f: f64) -> u16 {
        self.area.y + (f.clamp(0.0, 1.0) * self.area.h as f64).round() as u16
    }
    fn rect(&self, r: [f64; 4]) -> Rect {
        let (x0, y0) = (self.col(r[0]), self.row(r[1]));
        let (x1, y1) = (self.col(r[0] + r[2]), self.row(r[1] + r[3]));
        Rect { x: x0, y: y0, w: x1.saturating_sub(x0), h: y1.saturating_sub(y0) }
    }
}

/// Place the leaves under `node`. `origin` is the layer's own rectangle: a
/// leaf that doesn't start at its edge gives up its first column or row to
/// the separator before it.
fn walk(node: &LayoutNode, origin: Rect, map: &mut Mapper, plan: &mut Plan) {
    let r = map.rect(node.rect);
    if let Some(split) = &node.split {
        let after = map.rect(split.after.rect);
        if split.direction == "vertical" {
            let x = if r.x > origin.x { r.x + 1 } else { r.x };
            plan.lines.push(Line::Horizontal { x, y: after.y, len: r.right().saturating_sub(x) });
        } else {
            let y = if r.y > origin.y { r.y + 1 } else { r.y };
            plan.lines.push(Line::Vertical { x: after.x, y, len: r.bottom().saturating_sub(y) });
        }
        walk(&split.before, origin, map, plan);
        walk(&split.after, origin, map, plan);
    } else if let Some(block_id) = &node.block_id {
        let mut rect = r;
        if rect.x > origin.x && rect.w > 0 {
            rect.x += 1;
            rect.w -= 1;
        }
        if rect.y > origin.y && rect.h > 0 {
            rect.y += 1;
            rect.h -= 1;
        }
        plan.placements.push(Placement { block_id: block_id.clone(), rect });
    }
}

fn shrink(r: Rect) -> Rect {
    Rect { x: r.x + 1, y: r.y + 1, w: r.w.saturating_sub(2), h: r.h.saturating_sub(2) }
}

fn intersect(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.right().min(b.right());
    let y1 = a.bottom().min(b.bottom());
    Rect { x: x0, y: y0, w: x1.saturating_sub(x0), h: y1.saturating_sub(y0) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn window(layout: serde_json::Value) -> Window {
        serde_json::from_value(json!({
            "window_id": "window:1",
            "layers": [{"layer_id": "layer:1", "kind": "tiled", "bounds": [0, 0, 1, 1], "layout": layout, "blocks": []}],
        }))
        .unwrap()
    }

    fn leaf(id: &str, rect: [f64; 4]) -> serde_json::Value {
        json!({"rect": rect, "block_id": id})
    }

    fn split(dir: &str, rect: [f64; 4], before: serde_json::Value, after: serde_json::Value) -> serde_json::Value {
        json!({"rect": rect, "split": {"split_id": "s", "direction": dir, "ratio": 0.5, "before": before, "after": after}})
    }

    const AREA: Rect = Rect { x: 0, y: 0, w: 81, h: 24 };

    #[test]
    fn single_block_fills_area() {
        let p = plan(&window(leaf("a", [0.0, 0.0, 1.0, 1.0])), AREA);
        assert_eq!(p.placements, vec![Placement { block_id: "a".into(), rect: AREA }]);
        assert!(p.lines.is_empty());
    }

    #[test]
    fn side_by_side_shares_a_separator_column() {
        let w = window(split(
            "horizontal",
            [0.0, 0.0, 1.0, 1.0],
            leaf("a", [0.0, 0.0, 0.5, 1.0]),
            leaf("b", [0.5, 0.0, 0.5, 1.0]),
        ));
        let p = plan(&w, AREA);
        let a = p.rect_of("a").unwrap();
        let b = p.rect_of("b").unwrap();
        assert_eq!(a, Rect { x: 0, y: 0, w: 41, h: 24 });
        assert_eq!(b, Rect { x: 42, y: 0, w: 39, h: 24 });
        assert_eq!(p.lines, vec![Line::Vertical { x: 41, y: 0, len: 24 }]);
        // Every column is either content or the separator.
        assert_eq!(a.w + 1 + b.w, AREA.w);
    }

    #[test]
    fn nested_split_lines_stop_at_their_parent() {
        // a | (b over c)
        let w = window(split(
            "horizontal",
            [0.0, 0.0, 1.0, 1.0],
            leaf("a", [0.0, 0.0, 0.5, 1.0]),
            split("vertical", [0.5, 0.0, 0.5, 1.0], leaf("b", [0.5, 0.0, 0.5, 0.5]), leaf("c", [0.5, 0.5, 0.5, 0.5])),
        ));
        let p = plan(&w, AREA);
        assert_eq!(p.rect_of("b").unwrap(), Rect { x: 42, y: 0, w: 39, h: 12 });
        assert_eq!(p.rect_of("c").unwrap(), Rect { x: 42, y: 13, w: 39, h: 11 });
        assert!(p.lines.contains(&Line::Horizontal { x: 42, y: 12, len: 39 }));
    }

    #[test]
    fn zoomed_block_fills_window() {
        let mut w = window(split(
            "horizontal",
            [0.0, 0.0, 1.0, 1.0],
            leaf("a", [0.0, 0.0, 0.5, 1.0]),
            leaf("b", [0.5, 0.0, 0.5, 1.0]),
        ));
        w.tiled_zoomed_block_id = Some("b".into());
        w.zoomed_block_id = Some("b".into());
        let p = plan(&w, AREA);
        assert_eq!(p.placements, vec![Placement { block_id: "b".into(), rect: AREA }]);
    }
}
