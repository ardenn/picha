//! The list of folders to import from.

use adw::prelude::*;
use picha_core::database::{self, Database, DatabaseError, Source};
use relm4::{
    FactorySender, adw, gtk,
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
    type ParentWidget = adw::PreferencesGroup;

    view! {
        adw::ActionRow {
            // Otherwise an `&` in a name would be read as markup.
            set_use_markup: false,
            set_title: &self.source.name,
            set_subtitle: &self.subtitle(),
            set_sensitive: self.is_available,

            add_prefix = &gtk::Image {
                set_icon_name: Some("folder-symbolic"),
            },
        }
    }

    fn init_model(row: Self, _index: &DynamicIndex, _sender: FactorySender<Self>) -> Self {
        row
    }
}

impl SourceRow {
    fn subtitle(&self) -> String {
        if self.is_available {
            self.source.folder.display().to_string()
        } else {
            "Not connected".to_owned()
        }
    }
}

/// Reads the saved sources. This also looks at each folder, which can take a while on a network drive.
pub fn load() -> Result<Vec<SourceRow>, DatabaseError> {
    rows(&open_database()?)
}

/// Saves a source, and returns the new list.
pub fn add(source: &Source) -> Result<Vec<SourceRow>, DatabaseError> {
    let database = open_database()?;
    database.add_source(source)?;
    rows(&database)
}

fn open_database() -> Result<Database, DatabaseError> {
    Database::open(&database::default_path()?)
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

        assert_eq!(row(root.path()).subtitle(), root.path().to_str().unwrap());
        assert_eq!(row(&missing).subtitle(), "Not connected");
    }
}
