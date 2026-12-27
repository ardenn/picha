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
}

#[derive(Debug, Clone)]
pub enum Input {
    /// The window has started or finished a job.
    JobChanged(Option<Job>),
}

#[derive(Debug)]
pub enum Output {
    /// Import from this source.
    Import(Source),
}

#[relm4::factory(pub)]
impl FactoryComponent for SourceRow {
    type Init = Self;
    type Input = Input;
    type Output = Output;
    type CommandOutput = ();
    type ParentWidget = adw::PreferencesGroup;

    view! {
        // A list row with a title and subtitle, and room for widgets at either end.
        adw::ActionRow {
            // Otherwise an `&` in a name would be read as markup.
            set_use_markup: false,
            set_title: &self.source.name,
            set_subtitle: &self.subtitle(),
            set_sensitive: self.is_available,

            add_prefix = &gtk::Image {
                set_icon_name: Some("folder-symbolic"),
            },

            add_suffix = &gtk::Spinner {
                set_margin_horizontal: 12,
                set_spinning: true,
                #[watch]
                set_visible: self.is_importing(),
            },

            add_suffix = &gtk::Button {
                set_label: "Import",
                set_valign: gtk::Align::Center,
                #[watch]
                set_visible: !self.is_importing(),
                #[watch]
                set_sensitive: self.job.is_none(),
                connect_clicked[sender, source = self.source.clone()] => move |_| {
                    // Only fails if the window has been closed.
                    let _ = sender.output(Output::Import(source.clone()));
                },
            },
        }
    }

    fn init_model(row: Self, _index: &DynamicIndex, _sender: FactorySender<Self>) -> Self {
        row
    }

    fn update(&mut self, input: Input, _sender: FactorySender<Self>) {
        match input {
            Input::JobChanged(job) => self.job = job,
        }
    }
}

impl SourceRow {
    fn is_importing(&self) -> bool {
        self.job == Some(Job::Import(self.source.folder.clone()))
    }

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
