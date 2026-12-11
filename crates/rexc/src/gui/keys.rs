//! GTK key events to `client.key` events, and Ghostty-style shortcuts.

use gtk::gdk;
use gtk::gdk::prelude::*;
use serde_json::{Value, json};

use super::backend::{Cmd, Direction};
use super::keycodes::physical_key;

/// Ghostty's default Linux shortcuts, mapped to Rex: tabs are Rex windows
/// and splits are Rex blocks. Paste is handled by the caller because it
/// needs the clipboard.
pub enum Shortcut {
    Cmd(Cmd),
    Paste,
    /// Alt+N: the Nth tab, counting from 1.
    Tab(usize),
    LastTab,
    /// Ctrl+Shift+K: open the session menu, as Cmd+K does on the Mac.
    SessionMenu,
    /// Ctrl+Shift+R: rename the shown tab.
    RenameTab,
    /// Ctrl+Shift+C: copy the selection to the clipboard.
    Copy,
    /// Ctrl+= / Ctrl+-: grow or shrink the font by this many points.
    FontSize(i32),
    /// Ctrl+0: back to the configured font size.
    FontReset,
    /// Shift+PageUp/PageDown: scroll the focused pane by a page.
    ScrollPage(isize),
}

pub fn shortcut(keyval: gdk::Key, state: gdk::ModifierType) -> Option<Shortcut> {
    use gdk::ModifierType as M;
    let mods = state & (M::SHIFT_MASK | M::CONTROL_MASK | M::ALT_MASK | M::SUPER_MASK);
    let ctrl_shift = M::CONTROL_MASK | M::SHIFT_MASK;
    let ctrl_alt = M::CONTROL_MASK | M::ALT_MASK;
    let key = keyval.to_lower();
    Some(match (mods, key) {
        (m, k) if m == ctrl_shift && k == gdk::Key::t => Shortcut::Cmd(Cmd::NewTab),
        (m, k) if m == ctrl_shift && k == gdk::Key::w => Shortcut::Cmd(Cmd::ClosePane),
        (m, k) if m == ctrl_shift && k == gdk::Key::o => Shortcut::Cmd(Cmd::Split("horizontal")),
        (m, k) if m == ctrl_shift && k == gdk::Key::e => Shortcut::Cmd(Cmd::Split("vertical")),
        (m, k) if m == ctrl_shift && k == gdk::Key::v => Shortcut::Paste,
        (m, k) if m == ctrl_shift && k == gdk::Key::c => Shortcut::Copy,
        (m, k) if m == ctrl_shift && k == gdk::Key::n => Shortcut::Cmd(Cmd::NewSession),
        (m, k) if m == ctrl_shift && k == gdk::Key::k => Shortcut::SessionMenu,
        (m, k) if m == ctrl_shift && k == gdk::Key::r => Shortcut::RenameTab,
        (m, k) if m == ctrl_shift && (k == gdk::Key::Return || k == gdk::Key::KP_Enter) => Shortcut::Cmd(Cmd::Zoom),
        (m, k) if m == ctrl_shift && k == gdk::Key::bracketright => Shortcut::Cmd(Cmd::NextPane),
        (m, k) if m == ctrl_shift && k == gdk::Key::bracketleft => Shortcut::Cmd(Cmd::PreviousPane),
        (m, k) if m == M::CONTROL_MASK && k == gdk::Key::Page_Down => Shortcut::Cmd(Cmd::NextTab),
        (m, k) if m == M::CONTROL_MASK && k == gdk::Key::Page_Up => Shortcut::Cmd(Cmd::PreviousTab),
        (m, k) if m == ctrl_shift && k == gdk::Key::Tab => Shortcut::Cmd(Cmd::PreviousTab),
        (m, k) if m == ctrl_shift && k == gdk::Key::ISO_Left_Tab => Shortcut::Cmd(Cmd::PreviousTab),
        (m, k) if m == M::CONTROL_MASK && k == gdk::Key::Tab => Shortcut::Cmd(Cmd::NextTab),
        (m, k) if m == ctrl_alt && k == gdk::Key::Left => Shortcut::Cmd(Cmd::FocusDirection(Direction::Left)),
        (m, k) if m == ctrl_alt && k == gdk::Key::Right => Shortcut::Cmd(Cmd::FocusDirection(Direction::Right)),
        (m, k) if m == ctrl_alt && k == gdk::Key::Up => Shortcut::Cmd(Cmd::FocusDirection(Direction::Up)),
        (m, k) if m == ctrl_alt && k == gdk::Key::Down => Shortcut::Cmd(Cmd::FocusDirection(Direction::Down)),
        (m, k) if (m == M::CONTROL_MASK || m == ctrl_shift) && [gdk::Key::equal, gdk::Key::plus, gdk::Key::KP_Add].contains(&k) => {
            Shortcut::FontSize(1)
        }
        (m, k) if m == M::CONTROL_MASK && [gdk::Key::minus, gdk::Key::KP_Subtract].contains(&k) => Shortcut::FontSize(-1),
        (m, k) if m == M::CONTROL_MASK && [gdk::Key::_0, gdk::Key::KP_0].contains(&k) => Shortcut::FontReset,
        (m, k) if m == M::SHIFT_MASK && k == gdk::Key::Page_Up => Shortcut::ScrollPage(-1),
        (m, k) if m == M::SHIFT_MASK && k == gdk::Key::Page_Down => Shortcut::ScrollPage(1),
        (m, k) if m == M::ALT_MASK && k == gdk::Key::_9 => Shortcut::LastTab,
        (m, k) if m == M::ALT_MASK => {
            let n = k.to_unicode()?.to_digit(10)? as usize;
            if !(1..=8).contains(&n) {
                return None;
            }
            Shortcut::Tab(n)
        }
        _ => return None,
    })
}

/// The `mods` string `client.key` wants: names joined with `+` in its order.
pub fn mods(state: gdk::ModifierType) -> String {
    use gdk::ModifierType as M;
    let mut out = Vec::new();
    for (mask, name) in [
        (M::SHIFT_MASK, "shift"),
        (M::CONTROL_MASK, "ctrl"),
        (M::ALT_MASK, "alt"),
        (M::SUPER_MASK, "super"),
        (M::LOCK_MASK, "caps_lock"),
    ] {
        if state.contains(mask) {
            out.push(name);
        }
    }
    out.join("+")
}

/// Build a `client.key` key press. `text` is what the key typed: from the
/// input method when it committed text for this key, otherwise from the
/// keyval.
pub fn key_event(
    display: &gdk::Display,
    keyval: gdk::Key,
    keycode: u32,
    group: u32,
    state: gdk::ModifierType,
    committed: Option<String>,
) -> Value {
    use gdk::ModifierType as M;
    let text = committed.unwrap_or_else(|| {
        // With ctrl, alt, or super held the key types nothing itself; the
        // server encodes it from the key and modifiers.
        if state.intersects(M::CONTROL_MASK | M::ALT_MASK | M::SUPER_MASK) {
            return String::new();
        }
        match keyval.to_unicode() {
            Some(c) if !c.is_control() => c.to_string(),
            _ => String::new(),
        }
    });
    let consumed = if state.contains(M::SHIFT_MASK) && !text.is_empty() { "shift" } else { "" };
    json!({
        "key": physical_key(keycode),
        "mods": mods(state),
        "consumed_mods": consumed,
        "text": text,
        "unshifted_codepoint": unshifted(display, keycode, group).unwrap_or(0),
        "composing": false,
        "action": "press",
    })
}

/// Text from an input method that arrived outside any key press.
pub fn text_event(text: &str) -> Value {
    json!({
        "key": "unidentified",
        "mods": "",
        "consumed_mods": "",
        "text": text,
        "unshifted_codepoint": 0,
        "composing": false,
        "action": "press",
    })
}

/// What the key types at shift level 0 in the active layout group, so that
/// bindings such as ctrl+n follow the keyboard layout.
fn unshifted(display: &gdk::Display, keycode: u32, group: u32) -> Option<u32> {
    let entries = display.map_keycode(keycode)?;
    entries
        .iter()
        .find(|(k, _)| k.group() as u32 == group && k.level() == 0)
        .or_else(|| entries.iter().find(|(k, _)| k.level() == 0))
        .and_then(|(_, keyval)| keyval.to_unicode())
        .map(|c| c as u32)
}

/// A bare arrow key press, for turning the wheel into arrows.
pub fn arrow_event(up: bool) -> Value {
    json!({
        "key": if up { "arrow_up" } else { "arrow_down" },
        "mods": "",
        "consumed_mods": "",
        "text": "",
        "unshifted_codepoint": 0,
        "composing": false,
        "action": "press",
    })
}
