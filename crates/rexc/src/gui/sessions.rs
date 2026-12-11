//! The session menu: the header's title, which drops down a list of every
//! session to switch to, and a button for a new one.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use tokio::sync::mpsc;

use super::backend::{Cmd, SessionEntry};

pub struct SessionMenu {
    /// Goes in the header bar as its title widget.
    pub button: gtk::MenuButton,
    pub popover: gtk::Popover,
    title: gtk::Label,
    subtitle: gtk::Label,
    list: gtk::ListBox,
    /// The session each row stands for, by row index.
    targets: Rc<RefCell<Vec<String>>>,
    cmd: mpsc::UnboundedSender<Cmd>,
}

impl SessionMenu {
    pub fn new(cmd: mpsc::UnboundedSender<Cmd>) -> Self {
        // A title and subtitle like adw::WindowTitle, with an arrow.
        let title = gtk::Label::new(Some("rexc"));
        title.add_css_class("title");
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let subtitle = gtk::Label::new(Some("connecting…"));
        subtitle.add_css_class("subtitle");
        subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let titles = gtk::Box::new(gtk::Orientation::Vertical, 0);
        titles.set_valign(gtk::Align::Center);
        titles.append(&title);
        titles.append(&subtitle);
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.append(&titles);
        content.append(&gtk::Image::from_icon_name("pan-down-symbolic"));

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.add_css_class("navigation-sidebar");
        let scrolled = gtk::ScrolledWindow::new();
        scrolled.set_hscrollbar_policy(gtk::PolicyType::Never);
        scrolled.set_propagate_natural_height(true);
        scrolled.set_max_content_height(420);
        // Wide enough for a label and its tab count.
        list.set_size_request(280, -1);
        scrolled.set_child(Some(&list));

        let new_session = gtk::Button::with_label("New Session");
        new_session.add_css_class("flat");
        new_session.set_tooltip_text(Some("Ctrl+Shift+N"));

        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        body.append(&scrolled);
        body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        body.append(&new_session);
        let popover = gtk::Popover::new();
        popover.set_child(Some(&body));

        let button = gtk::MenuButton::new();
        button.set_child(Some(&content));
        button.add_css_class("flat");
        button.set_tooltip_text(Some("Sessions (Ctrl+Shift+K)"));
        button.set_popover(Some(&popover));

        let targets: Rc<RefCell<Vec<String>>> = Rc::default();
        {
            let targets = targets.clone();
            let popover = popover.clone();
            let cmd = cmd.clone();
            list.connect_row_activated(move |_, row| {
                let Ok(i) = usize::try_from(row.index()) else { return };
                if let Some(session_id) = targets.borrow().get(i).cloned() {
                    let _ = cmd.send(Cmd::SwitchSession { session_id, window_id: None });
                }
                popover.popdown();
            });
        }
        {
            let popover = popover.clone();
            let cmd = cmd.clone();
            new_session.connect_clicked(move |_| {
                let _ = cmd.send(Cmd::NewSession);
                popover.popdown();
            });
        }
        Self { button, popover, title, subtitle, list, targets, cmd }
    }

    pub fn set_title(&self, title: &str, subtitle: &str) {
        self.title.set_text(title);
        self.subtitle.set_text(subtitle);
    }

    /// List `sessions`, marking `current`.
    pub fn update(&self, sessions: &[SessionEntry], current: &str) {
        self.list.remove_all();
        let mut targets = Vec::new();
        for s in sessions {
            let name = if s.label.is_empty() { short_id(&s.session_id) } else { s.label.clone() };
            let label = gtk::Label::new(Some(&name));
            label.set_xalign(0.0);
            label.set_hexpand(true);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let tabs = match s.windows.len() {
                1 => "1 tab".to_owned(),
                n => format!("{n} tabs"),
            };
            let count = gtk::Label::new(Some(&tabs));
            count.add_css_class("dim-label");
            let check = gtk::Image::from_icon_name("object-select-symbolic");
            check.set_opacity(if s.session_id == current { 1.0 } else { 0.0 });
            let delete = gtk::Button::from_icon_name("user-trash-symbolic");
            delete.add_css_class("flat");
            delete.set_tooltip_text(Some("Delete Session…"));
            {
                let (cmd, popover, parent) = (self.cmd.clone(), self.popover.clone(), self.button.clone());
                let session_id = s.session_id.clone();
                let name = name.clone();
                delete.connect_clicked(move |_| {
                    popover.popdown();
                    confirm_delete(&parent, &name, session_id.clone(), cmd.clone());
                });
            }
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            line.append(&check);
            line.append(&label);
            line.append(&count);
            line.append(&delete);
            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&line));
            self.list.append(&row);
            targets.push(s.session_id.clone());
        }
        *self.targets.borrow_mut() = targets;
    }
}

/// Ask before destroying a session: its programs end with it.
fn confirm_delete(parent: &gtk::MenuButton, name: &str, session_id: String, cmd: mpsc::UnboundedSender<Cmd>) {
    let dialog = adw::AlertDialog::new(
        Some(&format!("Delete “{name}”?")),
        Some("Its tabs close, and the programs running in them are ended. This can't be undone."),
    );
    dialog.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(None, move |_, response| {
        if response == "delete" {
            let _ = cmd.send(Cmd::DestroySession(session_id.clone()));
        }
    });
    dialog.present(Some(parent));
}

fn short_id(id: &str) -> String {
    let hex: String = id.chars().filter(char::is_ascii_hexdigit).collect();
    format!("Session {}", &hex[hex.len().saturating_sub(6)..])
}
