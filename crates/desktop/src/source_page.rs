//! The page of a folder to import from.

use std::path::{Path, PathBuf};

use adw::{glib, prelude::*};
use picha_core::database::Source;
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::sources::SourceRow;

#[derive(Default)]
pub struct SourcePage {
    /// `None` until a source is chosen.
    row: Option<SourceRow>,
    /// Where files are imported to. `None` if the settings can't be read.
    import_folder: Option<PathBuf>,
}

#[derive(Debug)]
pub enum Input {
    Show {
        row: SourceRow,
        import_folder: Option<PathBuf>,
    },
    /// The button was clicked.
    Import,
}

#[derive(Debug)]
pub enum Output {
    /// Import from this source.
    Import(Source),
}

#[relm4::component(pub)]
impl Component for SourcePage {
    type Init = ();
    type Input = Input;
    type Output = Output;
    type CommandOutput = ();

    view! {
        // Keeps bars fixed at the top or bottom, with the content between them.
        adw::ToolbarView {
            // The title bar, with room for buttons at either end.
            add_top_bar = &adw::HeaderBar {
                // A title with a smaller line below it.
                #[wrap(Some)]
                set_title_widget = &adw::WindowTitle {
                    #[watch]
                    set_title: model.name(),
                    #[watch]
                    set_subtitle: &model.folder(),
                },

                pack_end = &gtk::Button {
                    set_label: "Import",
                    add_css_class: "suggested-action",
                    #[watch]
                    set_sensitive: model.can_import(),
                    connect_clicked => Input::Import,
                },
            },

            // A centred icon, title and description that fill the page.
            adw::StatusPage {
                #[watch]
                set_icon_name: Some(model.icon()),
                #[watch]
                set_title: model.state(),
                #[watch]
                set_description: Some(&model.description()),
            },
        }
    }

    fn init(
        (): Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = SourcePage::default();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        match input {
            Input::Show { row, import_folder } => {
                self.row = Some(row);
                self.import_folder = import_folder;
            }
            Input::Import => {
                if let Some(row) = &self.row {
                    // Only fails if the window has been closed.
                    let _ = sender.output(Output::Import(row.source.clone()));
                }
            }
        }
    }
}

impl SourcePage {
    fn name(&self) -> &str {
        self.row.as_ref().map_or("", |row| &row.source.name)
    }

    fn folder(&self) -> String {
        self.row
            .as_ref()
            .map(|row| short_path(&row.source.folder, &glib::home_dir()))
            .unwrap_or_default()
    }

    fn is_available(&self) -> bool {
        self.row.as_ref().is_some_and(|row| row.is_available)
    }

    fn is_importing(&self) -> bool {
        self.row.as_ref().is_some_and(SourceRow::is_importing)
    }

    /// Whether the source is there, and nothing else is running.
    fn can_import(&self) -> bool {
        let is_idle = self.row.as_ref().is_some_and(|row| row.job.is_none());
        is_idle && self.is_available() && self.import_folder.is_some()
    }

    fn icon(&self) -> &'static str {
        if self.is_available() {
            "folder-download-symbolic"
        } else {
            "folder-symbolic"
        }
    }

    fn state(&self) -> &'static str {
        if self.is_importing() {
            "Importing…"
        } else if self.is_available() {
            "Ready to Import"
        } else {
            "Not Connected"
        }
    }

    fn description(&self) -> String {
        if !self.is_available() {
            return "Connect it to import from it.".to_owned();
        }
        let Some(import_folder) = &self.import_folder else {
            return "There is no folder to import to. Choose one in the preferences.".to_owned();
        };
        let import_folder = short_path(import_folder, &glib::home_dir());
        // The description can have markup, so an `&` in the folder's name has to be escaped.
        let import_folder = glib::markup_escape_text(&import_folder);
        format!(
            "New photos and videos are copied to {import_folder}. The originals stay as they are."
        )
    }
}

/// Writes a path as people do, with `~` for the home folder.
fn short_path(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_paths_in_the_home_folder() {
        let short = |path| short_path(Path::new(path), Path::new("/home/me"));
        assert_eq!(short("/home/me/Pictures"), "~/Pictures");
        assert_eq!(short("/home/me"), "~");
        assert_eq!(short("/home/meg/Pictures"), "/home/meg/Pictures");
        assert_eq!(short("/run/media/me/disk"), "/run/media/me/disk");
    }

    #[test]
    fn only_imports_from_a_source_that_is_there_while_idle() {
        let row = SourceRow {
            source: Source::from_folder("/card".into()),
            is_available: true,
            job: None,
        };
        let page = |row| SourcePage {
            row: Some(row),
            import_folder: Some("/photos".into()),
        };
        assert!(page(row.clone()).can_import());
        let missing = SourceRow {
            is_available: false,
            ..row.clone()
        };
        assert!(!page(missing).can_import());
        let busy = SourceRow {
            job: Some(crate::app::Job::Sync),
            ..row
        };
        assert!(!page(busy).can_import());
    }
}
