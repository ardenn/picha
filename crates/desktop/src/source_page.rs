//! The page of a folder to import from.

use std::path::{Path, PathBuf};

use adw::{glib, prelude::*};
use picha_core::database::Source;
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::{progress::Activity, sources::SourceRow};

pub struct SourcePage {
    /// `None` until a source is chosen.
    row: Option<SourceRow>,
    /// Where files are imported to. `None` if the settings can't be read.
    import_folder: Option<PathBuf>,
    activity: Activity,
}

#[derive(Debug)]
pub enum Input {
    Show {
        row: SourceRow,
        import_folder: Option<PathBuf>,
        activity: Activity,
    },
    /// The button was clicked.
    Import,
}

#[derive(Debug)]
pub enum Output {
    /// Import from this source.
    Import(Source),
    /// Stop the import that is running.
    Cancel,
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
                    set_subtitle: &model.subtitle(),
                },

                pack_end = &gtk::Button {
                    set_label: "Import",
                    add_css_class: "suggested-action",
                    #[watch]
                    set_visible: !model.activity.is_here(),
                    #[watch]
                    set_sensitive: model.can_import(),
                    connect_clicked => Input::Import,
                },

                pack_end = &gtk::Button {
                    set_label: "Cancel",
                    #[watch]
                    set_visible: model.activity.is_here(),
                    #[watch]
                    set_sensitive: model.activity.can_cancel(),
                    connect_clicked[sender] => move |_| {
                        // Only fails if the window has been closed.
                        let _ = sender.output(Output::Cancel);
                    },
                },
            },

            add_top_bar = &gtk::ProgressBar {
                // Makes it thin, without rounded ends.
                add_css_class: "osd",
                #[watch]
                set_visible: model.activity.is_here(),
                #[watch]
                set_fraction: model.activity.fraction(),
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
        let model = SourcePage {
            row: None,
            import_folder: None,
            activity: Activity::Idle,
        };
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        match input {
            Input::Show {
                row,
                import_folder,
                activity,
            } => {
                self.row = Some(row);
                self.import_folder = import_folder;
                self.activity = activity;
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

    /// What the import is doing, or else the folder.
    fn subtitle(&self) -> String {
        if let Some(status) = self.activity.status() {
            return status.to_owned();
        }
        self.row
            .as_ref()
            .map(|row| short_path(&row.source.folder, &glib::home_dir()))
            .unwrap_or_default()
    }

    fn is_available(&self) -> bool {
        self.row.as_ref().is_some_and(|row| row.is_available)
    }

    fn destination(&self) -> String {
        self.import_folder
            .as_ref()
            .map(|folder| short_path(folder, &glib::home_dir()))
            .unwrap_or_default()
    }

    fn can_import(&self) -> bool {
        self.import_folder.is_some() && self.is_available() && self.activity == Activity::Idle
    }

    fn icon(&self) -> &'static str {
        if self.is_available() {
            "folder-download-symbolic"
        } else {
            "folder-symbolic"
        }
    }

    fn state(&self) -> &'static str {
        if self.activity.is_here() {
            "Importing"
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
        if self.import_folder.is_none() {
            return "There is no folder to import to. Choose one in the preferences.".to_owned();
        }
        // The description can have markup, so an `&` in the folder's name has to be escaped.
        let import_folder = glib::markup_escape_text(&self.destination());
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
        let page = |is_available, activity| SourcePage {
            row: Some(SourceRow {
                source: Source::from_folder("/card".into()),
                is_available,
            }),
            import_folder: Some("/import".into()),
            activity,
        };
        assert!(page(true, Activity::Idle).can_import());
        assert!(!page(false, Activity::Idle).can_import());
        assert!(!page(true, Activity::Elsewhere).can_import());
    }
}
