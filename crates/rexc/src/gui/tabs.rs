//! Rex windows as libadwaita tabs.
//!
//! The server owns the window list. The tab bar mirrors it: selecting,
//! closing, or dragging a tab sends a request, and the tabs change when the
//! next view arrives. Pages hold empty placeholders named after their
//! window ID; the terminal itself is drawn by one shared drawing area.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use rex_proto::types::{View, Window};
use tokio::sync::mpsc;

use super::backend::Cmd;

#[derive(Clone)]
pub struct Tabs {
    pub view: adw::TabView,
    pub bar: adw::TabBar,
    /// Set while mirroring a view, so the signals that causes don't turn
    /// into requests.
    syncing: Rc<Cell<bool>>,
    /// Pages a drag has taken out of the view. Until they come back, a
    /// view would see their windows missing and add them again.
    detached: Rc<Cell<u32>>,
    /// The newest view, applied once no page is out.
    latest: Rc<RefCell<Option<View>>>,
    /// What each block calls itself, by block.
    titles: Rc<RefCell<HashMap<String, Names>>>,
    cmd: mpsc::UnboundedSender<Cmd>,
}

impl Tabs {
    pub fn new(cmd: mpsc::UnboundedSender<Cmd>) -> Self {
        let view = adw::TabView::new();
        let bar = adw::TabBar::new();
        bar.set_view(Some(&view));
        bar.set_autohide(true);
        let syncing = Rc::new(Cell::new(false));

        {
            let syncing = syncing.clone();
            let cmd = cmd.clone();
            view.connect_selected_page_notify(move |v| {
                if syncing.get() {
                    return;
                }
                if let Some(page) = v.selected_page() {
                    let _ = cmd.send(Cmd::SelectTab(window_id(&page)));
                }
            });
        }
        {
            let syncing = syncing.clone();
            let cmd = cmd.clone();
            view.connect_close_page(move |v, page| {
                let ours = syncing.get();
                if !ours {
                    let _ = cmd.send(Cmd::CloseWindow(window_id(page)));
                }
                // Only the server closes tabs; a click asks it to.
                v.close_page_finish(page, ours);
                glib::Propagation::Stop
            });
        }
        // Right-clicking a tab offers to rename it.
        let menu = gio::Menu::new();
        menu.append(Some("Rename Tab…"), Some("tab.rename"));
        view.set_menu_model(Some(&menu));
        let menu_page: Rc<RefCell<Option<adw::TabPage>>> = Rc::default();
        {
            let menu_page = menu_page.clone();
            view.connect_setup_menu(move |_, page| {
                // Called with None when the menu closes, before its action
                // runs: keep the last page.
                if let Some(page) = page {
                    *menu_page.borrow_mut() = Some(page.clone());
                }
            });
        }
        let rename = gio::SimpleAction::new("rename", None);
        {
            let (bar, cmd) = (bar.clone(), cmd.clone());
            rename.connect_activate(move |_, _| {
                if let Some(page) = menu_page.borrow_mut().take() {
                    ask_rename(&bar, &page, cmd.clone());
                }
            });
        }
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&rename);
        bar.insert_action_group("tab", Some(&actions));
        view.insert_action_group("tab", Some(&actions));

        let detached = Rc::new(Cell::new(0u32));
        let latest: Rc<RefCell<Option<View>>> = Rc::default();
        let titles: Rc<RefCell<HashMap<String, Names>>> = Rc::default();
        {
            let syncing = syncing.clone();
            let detached = detached.clone();
            view.connect_page_detached(move |_, _, _| {
                if !syncing.get() {
                    detached.set(detached.get() + 1);
                }
            });
        }
        {
            let syncing = syncing.clone();
            let detached = detached.clone();
            let latest = latest.clone();
            let titles = titles.clone();
            view.connect_page_attached(move |tv, _, _| {
                if syncing.get() {
                    return;
                }
                detached.set(detached.get().saturating_sub(1));
                // The drag is over: catch up with what changed meanwhile.
                if detached.get() == 0
                    && let Some(view) = latest.borrow().as_ref()
                {
                    mirror(tv, &syncing, view, &titles.borrow());
                }
            });
        }
        {
            let syncing = syncing.clone();
            let cmd = cmd.clone();
            view.connect_page_reordered(move |v, page, pos| {
                if syncing.get() {
                    return;
                }
                let before = (pos + 1 < v.n_pages()).then(|| window_id(&v.nth_page(pos + 1)));
                let _ = cmd.send(Cmd::MoveWindow { window_id: window_id(page), before });
            });
        }
        Self { view, bar, syncing, detached, latest, titles, cmd }
    }

    /// Ask for a new name for the shown tab.
    pub fn rename_selected(&self) {
        if let Some(page) = self.view.selected_page() {
            ask_rename(&self.bar, &page, self.cmd.clone());
        }
    }

    /// Mirror `view` in the tabs, or once a dragged tab is back.
    pub fn sync(&self, view: &View) {
        *self.latest.borrow_mut() = Some(view.clone());
        self.remirror();
    }

    fn remirror(&self) {
        if self.detached.get() == 0
            && let Some(view) = self.latest.borrow().as_ref()
        {
            mirror(&self.view, &self.syncing, view, &self.titles.borrow());
        }
    }

    /// Note a terminal's new title and show it where a tab uses it.
    pub fn set_title(&self, block_id: String, title: String) {
        self.update(block_id, |n| n.title = title);
    }

    /// Note a terminal's new foreground program, likewise.
    pub fn set_program(&self, block_id: String, name: String) {
        self.update(block_id, |n| n.program = name);
    }

    fn update(&self, block_id: String, f: impl FnOnce(&mut Names)) {
        let mut titles = self.titles.borrow_mut();
        let names = titles.entry(block_id).or_default();
        let before = names.clone();
        f(names);
        let changed = *names != before;
        drop(titles);
        if changed {
            self.remirror();
        }
    }

    /// Forget every title: another session is shown.
    pub fn clear_titles(&self) {
        self.titles.borrow_mut().clear();
    }

    /// The name to show for `w`: its label if someone set one, or else what
    /// its focused terminal calls itself.
    pub fn title_of(&self, w: &Window) -> String {
        title_of(w, &self.titles.borrow())
    }
}

/// Make the tabs match `view`'s windows, their order, labels, and the
/// active one.
fn mirror(tv: &adw::TabView, syncing: &Cell<bool>, view: &View, titles: &HashMap<String, Names>) {
    syncing.set(true);

    // Close tabs whose window is gone, and any second tab for a window.
    let mut seen = std::collections::HashSet::new();
    let mut i = 0;
    while i < tv.n_pages() {
        let page = tv.nth_page(i);
        let id = window_id(&page);
        if view.windows.iter().any(|w| w.window_id == id) && seen.insert(id) {
            i += 1;
        } else {
            tv.close_page(&page);
        }
    }

    for (pos, w) in view.windows.iter().enumerate() {
        let page = match find(tv, &w.window_id) {
            Some(p) => p,
            None => {
                let placeholder = gtk::Box::new(gtk::Orientation::Vertical, 0);
                placeholder.set_widget_name(&w.window_id);
                tv.append(&placeholder)
            }
        };
        if tv.page_position(&page) != pos as i32 {
            tv.reorder_page(&page, pos as i32);
        }
        let title = title_of(w, titles);
        let title = if title.is_empty() { format!("Window {}", pos + 1) } else { title };
        if page.title() != title {
            page.set_title(&title);
        }
    }

    if let Some(active) = view.active_window_id.as_deref().and_then(|id| find(tv, id))
        && tv.selected_page().as_ref() != Some(&active)
    {
        tv.set_selected_page(&active);
    }
    syncing.set(false);
}

/// What a terminal calls itself, as the server reports it.
#[derive(Clone, Default, PartialEq)]
pub struct Names {
    /// The title its program set, such as Claude Code's; often empty.
    title: String,
    /// The foreground process, such as zsh or claude.
    program: String,
}

/// A tab's name: a label someone chose, else its focused terminal's title,
/// else the program in front there, as Rex for iOS shows it.
fn title_of(w: &Window, titles: &HashMap<String, Names>) -> String {
    let names = w.focused_block_id.as_ref().and_then(|b| titles.get(b));
    let own = names.and_then(|n| [&n.title, &n.program].into_iter().map(|s| s.trim()).find(|s| !s.is_empty()));
    match own {
        Some(name) if is_default_label(w) => name.to_owned(),
        _ => w.label.clone(),
    }
}

/// Whether `w` has the label the server makes from its ID, such as
/// "Window 89abcdef", rather than one someone chose.
fn is_default_label(w: &Window) -> bool {
    if w.label.is_empty() {
        return true;
    }
    let Some(short) = w.label.strip_prefix("Window ") else { return false };
    let hex: String = w.window_id.chars().filter(char::is_ascii_hexdigit).collect();
    short.len() >= 4 && short.chars().all(|c| c.is_ascii_hexdigit()) && hex.ends_with(&short.to_ascii_lowercase())
}

/// Ask for a tab's new name and send it as its window's label. An empty
/// name gives the window back the server's default label.
fn ask_rename(parent: &impl IsA<gtk::Widget>, page: &adw::TabPage, cmd: mpsc::UnboundedSender<Cmd>) {
    let dialog = adw::AlertDialog::new(Some("Rename Tab"), Some("Leave it empty for the default name."));
    let entry = gtk::Entry::new();
    entry.set_text(&page.title());
    entry.set_activates_default(true);
    entry.set_max_length(128);
    dialog.set_extra_child(Some(&entry));
    dialog.add_responses(&[("cancel", "Cancel"), ("rename", "Rename")]);
    dialog.set_response_appearance("rename", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("rename"));
    dialog.set_close_response("cancel");
    let window_id = window_id(page);
    let name = entry.clone();
    dialog.connect_response(None, move |_, response| {
        if response == "rename" {
            let label = name.text().trim().to_owned();
            let _ = cmd.send(Cmd::RenameWindow { window_id: window_id.clone(), label });
        }
    });
    dialog.present(Some(parent));
    // Type the name straight away; the whole old one is selected. From the
    // tab menu, the closing menu gives focus back to the tab after this
    // runs, so set it again once that is done.
    dialog.set_focus(Some(&entry));
    glib::idle_add_local_once(move || {
        dialog.set_focus(Some(&entry));
    });
}

fn window_id(page: &adw::TabPage) -> String {
    page.child().widget_name().to_string()
}

fn find(tv: &adw::TabView, id: &str) -> Option<adw::TabPage> {
    (0..tv.n_pages()).map(|i| tv.nth_page(i)).find(|p| window_id(p) == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(label: &str) -> Window {
        serde_json::from_value(serde_json::json!({
            "window_id": "window:0193a1b2-c3d4-7e5f-8a9b-0c1d89abcdef",
            "label": label,
            "focused_block_id": "block:1",
            "layers": [],
        }))
        .unwrap()
    }

    #[test]
    fn program_titles_replace_only_default_labels() {
        let names = |title: &str, program: &str| Names { title: title.into(), program: program.into() };
        let titles = HashMap::from([("block:1".to_owned(), names("claude: fix tabs", "claude"))]);
        assert_eq!(title_of(&window("Window 89abcdef"), &titles), "claude: fix tabs");
        let untitled = HashMap::from([("block:1".to_owned(), names("", "antigravity"))]);
        assert_eq!(title_of(&window("Window 89abcdef"), &untitled), "antigravity");
        assert_eq!(title_of(&window(""), &titles), "claude: fix tabs");
        assert_eq!(title_of(&window("build log"), &titles), "build log");
        assert_eq!(title_of(&window("Window 12345678"), &titles), "Window 12345678");
        assert_eq!(title_of(&window("Window 89abcdef"), &HashMap::new()), "Window 89abcdef");
    }
}
