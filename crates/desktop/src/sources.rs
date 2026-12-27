//! The list of folders to import from.

use adw::prelude::*;
use picha_core::database::{Database, DatabaseError, Source};
use relm4::{
    FactorySender, RelmWidgetExt, adw, gtk,
    prelude::{DynamicIndex, FactoryComponent},
};

/// A source, as shown in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRow {
    pub source: Source,
    /// Whether its folder is there at the moment. A card's isn't when the card is taken out.
    pub is_available: bool,
}

#[relm4::factory(pub)]
impl FactoryComponent for SourceRow {
    type Init = Self;
    type Input = ();
    type Output = ();
    type CommandOutput = ();
    type ParentWidget = gtk::ListBox;

    view! {
        gtk::Box {
            set_spacing: 12,

            gtk::Image {
                set_icon_name: Some("folder-symbolic"),
            },

            gtk::Label {
                set_label: &self.source.name,
                set_xalign: 0.0,
                set_hexpand: true,
                set_ellipsize: gtk::pango::EllipsizeMode::End,
                set_class_active: ("dim-label", !self.is_available),
            },

            gtk::Label {
                set_label: "Not connected",
                add_css_class: "caption",
                add_css_class: "dim-label",
                set_visible: !self.is_available,
            },
        }
    }

    fn init_model(row: Self, _index: &DynamicIndex, _sender: FactorySender<Self>) -> Self {
        row
    }
}

/// Reads the saved sources. This also looks at each folder, which can take a while on a network drive.
pub fn load() -> Result<Vec<SourceRow>, DatabaseError> {
    rows(&Database::open_default()?)
}

/// Saves a source, and returns the new list.
pub fn add(source: &Source) -> Result<Vec<SourceRow>, DatabaseError> {
    let database = Database::open_default()?;
    database.add_source(source)?;
    rows(&database)
}

fn rows(database: &Database) -> Result<Vec<SourceRow>, DatabaseError> {
    let sources = database.sources()?;
    Ok(sources
        .into_iter()
        .map(|source| SourceRow {
            is_available: source.folder.is_dir(),
            source,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn shows_which_sources_are_there() {
        let root = tempfile::tempdir().unwrap();
        let database = Database::open(&root.path().join("state.db")).unwrap();
        let missing = root.path().join("card");
        for folder in [root.path(), &missing] {
            let source = Source::from_folder(folder.to_owned());
            database.add_source(&source).unwrap();
        }

        let rows = rows(&database).unwrap();
        let row = |folder: &Path| rows.iter().find(|row| row.source.folder == folder).unwrap();

        assert!(row(root.path()).is_available);
        assert!(!row(&missing).is_available);
    }
}
