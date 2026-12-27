//! The list of folders to import from.

use adw::prelude::*;
use picha_core::database::{self, Database, DatabaseError, Source};
use relm4::{
    FactorySender, RelmWidgetExt, adw, gtk,
    prelude::{DynamicIndex, FactoryComponent},
};

use crate::app::Job;

/// A source, as shown in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRow {
    pub source: Source,
    /// Whether its folder is there at the moment. A card's isn't when the card is taken out.
    pub is_available: bool,
    /// What the window is doing, which may be an import from another source.
    pub job: Option<Job>,
    /// How far the import that is running has got, whichever source it is from.
    pub percent: u8,
}

#[derive(Debug, Clone)]
pub enum Input {
    /// The window has started or finished a job.
    JobChanged(Option<Job>),
    Percent(u8),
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
                add_css_class: "caption",
                add_css_class: "dim-label",
                // Keeps the digits the same width, so that the text doesn't jump about.
                add_css_class: "numeric",
                #[watch]
                set_label: &format!("{}%", self.percent),
                #[watch]
                set_visible: self.is_importing(),
            },
        }
    }

    fn init_model(row: Self, _index: &DynamicIndex, _sender: FactorySender<Self>) -> Self {
        row
    }

    fn update(&mut self, input: Input, _sender: FactorySender<Self>) {
        match input {
            Input::JobChanged(job) => {
                self.job = job;
                self.percent = 0;
            }
            Input::Percent(percent) => self.percent = percent,
        }
    }
}

impl SourceRow {
    pub fn is_importing(&self) -> bool {
        self.job == Some(Job::Import(self.source.folder.clone()))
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

pub fn open_database() -> Result<Database, DatabaseError> {
    Database::open(&database::default_path()?)
}

fn rows(database: &Database) -> Result<Vec<SourceRow>, DatabaseError> {
    let sources = database.sources()?;
    Ok(sources
        .into_iter()
        .map(|source| SourceRow {
            is_available: source.folder.is_dir(),
            source,
            job: None,
            percent: 0,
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
