//! Typed results for the methods the client uses. Unknown fields are
//! ignored, because newer servers add them.

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionList {
    #[serde(default, deserialize_with = "null_as_default")]
    pub sessions: Vec<SessionSummary>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Created {
    pub session_id: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub initial_windows: Vec<CreatedWindow>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreatedWindow {
    #[serde(default)]
    pub window_id: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub block_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Attached {
    pub client_id: String,
    pub view: View,
}

/// A session's windows and layouts, as `session.view` returns them.
#[derive(Debug, Clone, Deserialize)]
pub struct View {
    pub revision: u64,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub active_window_id: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub windows: Vec<Window>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Window {
    pub window_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub focused_block_id: Option<String>,
    /// The focused block, if zoomed to fill the window. If it differs from
    /// `tiled_zoomed_block_id`, it is in a floating layer.
    #[serde(default)]
    pub zoomed_block_id: Option<String>,
    /// The tiled-layer block zoomed to fill the window, behind floating layers.
    #[serde(default)]
    pub tiled_zoomed_block_id: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub layers: Vec<Layer>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Layer {
    pub layer_id: String,
    pub kind: String,
    /// `[x, y, w, h]` as fractions of the window.
    #[serde(default)]
    pub bounds: Option<[f64; 4]>,
    /// `minimized` means don't draw it. Absent for a normal layer.
    #[serde(default)]
    pub state: Option<String>,
    /// The split tree; null when the layer is empty.
    #[serde(default)]
    pub layout: Option<LayoutNode>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub blocks: Vec<BlockInfo>,
}

/// A node of a layer's split tree. Exactly one of `block_id` and `split`
/// is set. `rect` is `[x, y, w, h]` as fractions of the window.
#[derive(Debug, Clone, Deserialize)]
pub struct LayoutNode {
    pub rect: [f64; 4],
    #[serde(default)]
    pub block_id: Option<String>,
    #[serde(default)]
    pub split: Option<Box<Split>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Split {
    #[serde(default)]
    pub split_id: Option<String>,
    /// `horizontal` puts `before` left of `after`; `vertical` puts it above.
    pub direction: String,
    #[serde(default)]
    pub ratio: f64,
    pub before: LayoutNode,
    pub after: LayoutNode,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BlockInfo {
    pub block_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub creator_name: String,
    #[serde(default)]
    pub flavor: String,
    #[serde(default)]
    pub owner: Option<String>,
}

impl View {
    /// Every block in every window, in window order.
    pub fn blocks(&self) -> impl Iterator<Item = (&Window, &BlockInfo)> {
        self.windows
            .iter()
            .flat_map(|w| w.layers.iter().flat_map(move |l| l.blocks.iter().map(move |b| (w, b))))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Ticket {
    pub ticket: String,
    #[serde(default)]
    pub expires_in_ms: u64,
}

fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}
