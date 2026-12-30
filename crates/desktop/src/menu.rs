//! The main menu, with the dialogs it opens other than the preferences.

use adw::{gio, prelude::*};
use picha_core::folders;
use relm4::{adw, gtk};

const WEBSITE: &str = "https://picha.makalila.dev";
const ISSUES: &str = "https://github.com/ardenn/picha/issues";

/// The main menu. The window has to have the actions of [`add_actions`] and `win.preferences`.
pub fn main_menu() -> gio::Menu {
    let help = gio::Menu::new();
    help.append(Some("Keyboard Shortcuts"), Some("win.shortcuts"));
    help.append(Some("About Picha"), Some("win.about"));
    let menu = gio::Menu::new();
    menu.append(Some("Preferences"), Some("win.preferences"));
    menu.append_section(None, &help);
    menu
}

pub fn add_actions(window: &adw::ApplicationWindow) {
    add_action(window, "shortcuts", |window| {
        shortcuts().present(Some(window));
    });
    add_action(window, "about", |window| about().present(Some(window)));
    relm4::main_application().set_accels_for_action("win.shortcuts", &["<Ctrl>question"]);
}

fn add_action(
    window: &adw::ApplicationWindow,
    name: &str,
    open: impl Fn(&adw::ApplicationWindow) + 'static,
) {
    let action = gio::SimpleAction::new(name, None);
    // The window owns the action, so owning the window in turn would keep both forever.
    let window_ref = window.downgrade();
    action.connect_activate(move |_, _| {
        if let Some(window) = window_ref.upgrade() {
            open(&window);
        }
    });
    window.add_action(&action);
}

/// Lists the keys. They are handled in `app.rs`, `library.rs` and `viewer/mod.rs`.
fn shortcuts() -> adw::ShortcutsDialog {
    let dialog = adw::ShortcutsDialog::new();
    for (title, items) in [
        (
            "General",
            &[
                ("Preferences", "<Ctrl>comma"),
                ("Keyboard Shortcuts", "<Ctrl>question"),
                ("Main Menu", "F10"),
            ][..],
        ),
        (
            "Library",
            &[("Select All", "<Ctrl>a"), ("Move to Trash", "Delete")],
        ),
        (
            "Viewer",
            &[
                ("Previous", "Left"),
                ("Next", "Right"),
                ("Full Screen", "F11"),
                ("Leave Full Screen or Close", "Escape"),
            ],
        ),
        (
            "Videos",
            &[
                ("Play or Pause", "space"),
                ("One Frame Back", "comma"),
                ("One Frame Forwards", "period"),
                ("Save Frame", "s"),
            ],
        ),
    ] {
        let section = adw::ShortcutsSection::new(Some(title));
        for (title, keys) in items {
            section.add(adw::ShortcutsItem::new(title, keys));
        }
        dialog.add(section);
    }
    dialog
}

fn about() -> adw::AboutDialog {
    let version = env!("CARGO_PKG_VERSION");
    let version = if folders::IS_DEV {
        format!("{version} (debug build)")
    } else {
        version.to_owned()
    };
    let dialog = adw::AboutDialog::builder()
        .application_name("Picha")
        // The same for debug builds, which don't have an icon of their own.
        .application_icon("dev.makalila.Picha")
        .version(version)
        .developer_name("Makalila")
        .comments(
            "Import, prepare and upload photos to Immich. Picha isn't part of the Immich project.",
        )
        .license_type(gtk::License::Gpl30)
        .website(WEBSITE)
        .issue_url(ISSUES)
        .build();
    dialog.add_legal_section(
        "Maps and Time Zones",
        Some("© OpenStreetMap contributors"),
        gtk::License::Custom,
        Some(
            "The data is available under the \
             <a href=\"https://www.openstreetmap.org/copyright\">Open Database License</a>.",
        ),
    );
    dialog
}
