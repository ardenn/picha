//! The list of folders to import from.

use std::path::{Path, PathBuf};

use adw::prelude::*;
use anyhow::Context;
use picha_core::{
    database::{Database, DatabaseError, Source},
    hash::{Checksum, hash_file},
    scan::MediaFile,
    source,
};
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
    /// How many of its files haven't been imported, as far as is known.
    pub new_files: usize,
}

#[derive(Debug)]
pub enum Input {
    /// The number of new files has been counted.
    NewFiles(usize),
}

#[relm4::factory(pub)]
impl FactoryComponent for SourceRow {
    type Init = Self;
    type Input = Input;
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

            gtk::Label {
                set_valign: gtk::Align::Center,
                set_tooltip_text: Some("New Files"),
                // Both are in `style.css`.
                add_css_class: "badge",
                add_css_class: "new",
                #[watch]
                set_label: &self.new_files.to_string(),
                #[watch]
                set_visible: self.is_available && self.new_files > 0,
            },
        }
    }

    fn init_model(row: Self, _index: &DynamicIndex, _sender: FactorySender<Self>) -> Self {
        row
    }

    fn update(&mut self, input: Input, _sender: FactorySender<Self>) {
        match input {
            Input::NewFiles(count) => self.new_files = count,
        }
    }
}

/// Reads the saved sources. This also looks at each folder, which can take a while on a network drive.
pub fn load() -> Result<Vec<SourceRow>, DatabaseError> {
    rows(&Database::open_default()?)
}

/// Whether there has never been anything to import from. Without sources but with imports, the user removed them.
pub fn needs_first() -> Result<bool, DatabaseError> {
    let database = Database::open_default()?;
    Ok(database.sources()?.is_empty() && !database.has_imports()?)
}

/// Changes what is remembered about these files, which are in `folder`. `change` is called with the checksum of each.
pub fn override_records(
    folder: &Path,
    files: &[MediaFile],
    change: fn(&Database, &Checksum) -> Result<(), DatabaseError>,
) -> Result<(), DatabaseError> {
    let database = Database::open_default()?;
    for file in files {
        // One that was never read has no records.
        if let Some(checksum) = database.saved_checksum(folder, file)? {
            change(&database, &checksum)?;
        }
    }
    Ok(())
}

/// Remembers that these files, which are in `folder`, aren't to be uploaded with the rest. One that was never read is read
/// now, as that is how it is recognised later.
pub fn leave_out(folder: &Path, files: &[MediaFile]) -> anyhow::Result<()> {
    let database = Database::open_default()?;
    for file in files {
        let checksum = if let Some(checksum) = database.saved_checksum(folder, file)? {
            checksum
        } else {
            let checksum = hash_file(&file.path)
                .with_context(|| format!("could not read {}", file.path.display()))?;
            database.save_checksum(folder, file, &checksum)?;
            checksum
        };
        database.leave_out(&checksum)?;
    }
    Ok(())
}

/// Saves a source, and returns the new list.
pub fn add(source: &Source) -> Result<Vec<SourceRow>, DatabaseError> {
    let database = Database::open_default()?;
    database.add_source(source)?;
    rows(&database)
}

/// Counts the files in each of these folders that haven't been imported.
pub fn count_new(
    folders: &[PathBuf],
    report: impl Fn(PathBuf, usize),
) -> Result<(), DatabaseError> {
    let database = Database::open_default()?;
    for folder in folders {
        let files = source::list(&database, folder)?;
        let new = files
            .iter()
            .filter(|file| !file.is_imported && !file.is_declined)
            .count();
        report(folder.clone(), new);
    }
    Ok(())
}

fn rows(database: &Database) -> Result<Vec<SourceRow>, DatabaseError> {
    let sources = database.sources()?;
    Ok(sources
        .into_iter()
        .map(|source| SourceRow {
            is_available: source.folder.is_dir(),
            source,
            new_files: 0,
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
