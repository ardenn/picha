//! The dialog that comes before an import: which files are in Immich already, and what to do with them.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

use adw::prelude::*;
use picha_core::{
    compare::{self, Comparison},
    database::{Database, Source},
    immich::Client,
    import::Compared,
    local_time::{self, Recorded},
    scan::MediaFile,
    source,
};
use relm4::{Component, ComponentParts, ComponentSender, RelmWidgetExt, Sender, adw, gtk};

use crate::{source_files::date, source_page::After};

/// How long to look before the dialog appears. Often there is nothing to ask by then.
const PATIENCE: Duration = Duration::from_millis(700);

/// How many rows a list of files shows without scrolling.
const MAX_ROWS: usize = 8;
const ROW_HEIGHT: i32 = 26;

pub struct Compare {
    source: Source,
    after: After,
    /// Whether the user asked for the comparison itself, and not for an import.
    is_asked_for: bool,
    window: adw::ApplicationWindow,
    state: State,
    /// Imports what is in Immich as well.
    with_in_immich: bool,
    /// Keeps what was passed over out of uploads.
    leaves_out: bool,
}

enum State {
    /// This many files have been read, of so many.
    Looking(usize, usize),
    Failed(String),
    Found(Comparison),
}

pub struct Init {
    pub source: Source,
    pub after: After,
    pub is_asked_for: bool,
    /// `None` if there is no connection to a server.
    pub client: Option<Client>,
    pub window: adw::ApplicationWindow,
}

#[derive(Debug)]
pub enum Input {
    WithInImmich(bool),
    LeaveOut(bool),
    Import,
}

#[derive(Debug)]
pub enum Output {
    Import(Source, After, Compared),
    /// The dialog was closed, with or without an import.
    Closed,
}

#[derive(Debug)]
pub enum CommandOutput {
    /// It is taking a while.
    Waited,
    Read(usize, usize),
    Compared(anyhow::Result<Comparison>),
}

#[relm4::component(pub)]
impl Component for Compare {
    type Init = Init;
    type Input = Input;
    type Output = Output;
    type CommandOutput = CommandOutput;

    view! {
        // Shown inside the window, over the rest of it.
        adw::Dialog {
            set_title: "Compare with Immich",
            set_content_width: 560,
            set_content_height: 620,
            connect_closed[sender] => move |_| {
                // Only fails if the window has been closed.
                let _ = sender.output(Output::Closed);
            },

            #[wrap(Some)]
            set_child = &adw::ToolbarView {
                add_top_bar = &adw::HeaderBar {
                    // The buttons at either end take their place.
                    set_show_start_title_buttons: false,
                    set_show_end_title_buttons: false,

                    #[wrap(Some)]
                    set_title_widget = &adw::WindowTitle {
                        set_title: "Compare with Immich",
                        set_subtitle: &model.source.name,
                    },
                    pack_start = &gtk::Button {
                        set_label: "Cancel",
                        connect_clicked[root] => move |_| {
                            root.close();
                        },
                    },
                    pack_end = &gtk::Button {
                        #[watch]
                        set_class_active: ("suggested-action", !matches!(model.state, State::Failed(_))),
                        #[watch]
                        set_visible: !matches!(model.state, State::Looking(..)),
                        #[watch]
                        set_label: &model.import_label(),
                        connect_clicked => Input::Import,
                    },
                },

                // Shows one of its children at a time.
                gtk::Stack {
                    add_named[Some("looking")] = &gtk::Box {
                        set_orientation: gtk::Orientation::Vertical,
                        set_valign: gtk::Align::Center,
                        set_spacing: 12,

                        adw::Spinner {
                            set_height_request: 32,
                        },
                        gtk::Label {
                            add_css_class: "dim-label",
                            #[watch]
                            set_label: &model.progress(),
                        },
                    },

                    // A centred icon, title and description that fill the dialog.
                    add_named[Some("message")] = &adw::StatusPage {
                        #[watch]
                        set_icon_name: Some(model.message().icon),
                        #[watch]
                        set_title: model.message().title,
                        #[watch]
                        set_description: Some(&model.message().text),
                    },

                    // A scrolling page of `PreferencesGroup`s.
                    add_named[Some("found")] = &adw::PreferencesPage {
                        // A titled list of rows, drawn as one rounded box.
                        add = &adw::PreferencesGroup {
                            #[watch]
                            set_title: &format!("{} Already in Immich", model.found().in_immich.len()),
                            #[watch]
                            set_description: Some(&in_immich_text(model.found().in_bin)),

                            // A row with a switch.
                            adw::SwitchRow {
                                set_title: "Import Them Again",
                                set_active: model.with_in_immich,
                                connect_active_notify[sender] => move |row| {
                                    sender.input(Input::WithInImmich(row.is_active()));
                                },
                            },
                            // A row that opens to show more below it.
                            #[name = "in_immich"]
                            adw::ExpanderRow {
                                set_title: "Show Files",
                            },
                        },

                        add = &adw::PreferencesGroup {
                            #[watch]
                            set_visible: !model.found().passed_over.is_empty(),
                            #[watch]
                            set_title: &format!("{} Not Uploaded Before", model.found().passed_over.len()),
                            set_description: Some(
                                "These aren’t in Immich, but something from this source that was taken later is. You \
                                 probably chose not to upload them.",
                            ),

                            adw::SwitchRow {
                                set_title: "Leave Out of Uploads",
                                set_subtitle: "They are imported, and are under Left Out in the library",
                                set_active: model.leaves_out,
                                connect_active_notify[sender] => move |row| {
                                    sender.input(Input::LeaveOut(row.is_active()));
                                },
                            },
                            #[name = "passed_over"]
                            adw::ExpanderRow {
                                set_title: "Show Files",
                            },
                        },

                        add = &adw::PreferencesGroup {
                            #[watch]
                            set_title: &format!("{} New", model.found().new.len()),
                            set_description: Some(
                                "Files that were renamed, or whose time was corrected before their upload, count as \
                                 new. Picha can’t recognise those.",
                            ),
                        },
                    },

                    // Has to come after the children, as it can only show one that it has.
                    #[watch]
                    set_visible_child_name: model.view(),
                },
            },
        }
    }

    fn init(init: Init, root: Self::Root, sender: ComponentSender<Self>) -> ComponentParts<Self> {
        let model = Compare {
            source: init.source,
            after: init.after,
            is_asked_for: init.is_asked_for,
            window: init.window,
            state: State::Looking(0, 0),
            with_in_immich: false,
            leaves_out: true,
        };
        let widgets = view_output!();
        if model.is_asked_for {
            root.present(Some(&model.window));
        } else {
            sender.oneshot_command(async {
                relm4::tokio::time::sleep(PATIENCE).await;
                CommandOutput::Waited
            });
        }
        let folder = model.source.folder.clone();
        sender.command(move |output, shutdown| {
            shutdown
                .register(async move {
                    let result = look(client_or_error(init.client), folder, &output).await;
                    // Only fails if the dialog is gone.
                    let _ = output.send(CommandOutput::Compared(result));
                })
                .drop_on_shutdown()
        });
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::WithInImmich(with_in_immich) => self.with_in_immich = with_in_immich,
            Input::LeaveOut(leaves_out) => self.leaves_out = leaves_out,
            Input::Import => self.import(&sender, root),
        }
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        output: CommandOutput,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match output {
            CommandOutput::Waited => {
                if matches!(self.state, State::Looking(..)) {
                    root.present(Some(&self.window));
                }
            }
            CommandOutput::Read(done, all) => self.state = State::Looking(done, all),
            CommandOutput::Compared(Err(error)) => {
                self.state = State::Failed(format!("{error:#}"));
                root.present(Some(&self.window));
            }
            CommandOutput::Compared(Ok(found)) => {
                let is_empty = found.in_immich.is_empty();
                widgets.in_immich.add_row(&file_list(&found.in_immich));
                widgets.passed_over.add_row(&file_list(&found.passed_over));
                self.state = State::Found(found);
                if is_empty && !self.is_asked_for {
                    self.import(&sender, root);
                } else {
                    root.present(Some(&self.window));
                }
            }
        }
        self.update_view(widgets, sender);
    }
}

impl Compare {
    /// What was found, or nothing until then.
    fn found(&self) -> &Comparison {
        static NOTHING: Comparison = Comparison {
            in_immich: Vec::new(),
            in_bin: 0,
            passed_over: Vec::new(),
            new: Vec::new(),
        };
        match &self.state {
            State::Found(found) => found,
            State::Looking(..) | State::Failed(_) => &NOTHING,
        }
    }

    fn import(&self, sender: &ComponentSender<Self>, root: &adw::Dialog) {
        let output = Output::Import(self.source.clone(), self.after, self.choices());
        // Only fails if the window has been closed.
        let _ = sender.output(output);
        // It isn't open if there was nothing to ask.
        if root.parent().is_some() {
            root.close();
        }
    }

    fn choices(&self) -> Compared {
        let paths = |files: &[MediaFile], is_wanted: bool| {
            let files = files.iter().filter(|_| is_wanted);
            files.map(|file| file.path.clone()).collect()
        };
        let found = self.found();
        Compared {
            in_immich: paths(&found.in_immich, !self.with_in_immich),
            passed_over: paths(&found.passed_over, self.leaves_out),
        }
    }

    fn import_label(&self) -> String {
        if matches!(self.state, State::Failed(_)) {
            return "Import Anyway".to_owned();
        }
        let found = self.found();
        let mut count = found.passed_over.len() + found.new.len();
        if self.with_in_immich {
            count += found.in_immich.len();
        }
        match count {
            // They are still remembered, so that they no longer count as new.
            0 => "Skip All".to_owned(),
            _ => format!("Import {count}"),
        }
    }

    fn progress(&self) -> String {
        match self.state {
            State::Looking(done, all) if done < all => {
                format!("Reading when files were taken: {done} of {all}")
            }
            _ => "Looking in Immich…".to_owned(),
        }
    }

    /// The name of the child to show below the title bar.
    fn view(&self) -> &'static str {
        match &self.state {
            State::Looking(..) => "looking",
            State::Found(found) if !found.in_immich.is_empty() => "found",
            State::Found(_) | State::Failed(_) => "message",
        }
    }

    fn message(&self) -> Message {
        match &self.state {
            State::Failed(reason) => Message {
                icon: "dialog-warning-symbolic",
                title: "Couldn’t Compare with Immich",
                text: format!(
                    "{}\n\nIf some of these files were uploaded without Picha, importing them can lead to second copies \
                     in Immich.",
                    // The description is read as markup.
                    adw::glib::markup_escape_text(reason)
                ),
            },
            State::Looking(..) | State::Found(_) => Message {
                icon: "object-select-symbolic",
                title: "All New",
                text: "Nothing in this source has the same name and time as something in Immich."
                    .to_owned(),
            },
        }
    }
}

struct Message {
    icon: &'static str,
    title: &'static str,
    text: String,
}

fn client_or_error(client: Option<Client>) -> anyhow::Result<Client> {
    client.ok_or_else(|| anyhow::anyhow!("There is no connection to Immich."))
}

/// Reads when the new files in `folder` were taken, and looks them up.
async fn look(
    client: anyhow::Result<Client>,
    folder: PathBuf,
    output: &Sender<CommandOutput>,
) -> anyhow::Result<Comparison> {
    let client = client?;
    let output = output.clone();
    let files = relm4::spawn_blocking(move || read_new(&folder, &output)).await??;
    match compare::compare(&client, files).await {
        Err(error) if error.is_forbidden() => {
            anyhow::bail!("The API key needs the permission asset.read.")
        }
        result => Ok(result?),
    }
}

/// Reads when each new file in `folder` was taken. Stops early once nobody listens to `output`.
fn read_new(
    folder: &Path,
    output: &Sender<CommandOutput>,
) -> anyhow::Result<Vec<(MediaFile, Recorded)>> {
    let database = Database::open_default()?;
    let new: Vec<MediaFile> = source::list(&database, folder)?
        .into_iter()
        .filter(|file| !file.is_imported)
        .map(|file| file.file)
        .collect();
    let mut times = HashMap::new();
    local_time::read(&database, folder, &new, |batch| {
        times.extend(
            batch
                .into_iter()
                .map(|(file, recorded)| (&file.path, recorded)),
        );
        output
            .send(CommandOutput::Read(times.len(), new.len()))
            .is_ok()
    })?;
    Ok(new
        .iter()
        .map(|file| (file.clone(), times.remove(&file.path).unwrap_or_default()))
        .collect())
}

fn in_immich_text(in_bin: usize) -> String {
    let text = "They have the same name and time as something in Immich, so Picha doesn’t copy them. It reads each one \
                once to remember it, after importing the rest.";
    match in_bin {
        0 => text.to_owned(),
        1 => format!("{text} One of them is in Immich’s trash."),
        _ => format!("{text} {in_bin} of them are in Immich’s trash."),
    }
}

/// A list of names and dates that scrolls. It only has widgets for the rows on screen, as there can be thousands.
fn file_list(files: &[MediaFile]) -> gtk::ScrolledWindow {
    let lines: Vec<String> = files
        .iter()
        .map(|file| {
            let name = file.path.file_name().unwrap_or_default();
            format!("{}  ·  {}", name.to_string_lossy(), date(file.modified))
        })
        .collect();
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let rows = i32::try_from(lines.len().min(MAX_ROWS)).unwrap_or_default();
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let label = gtk::Label::builder()
            .xalign(0.0)
            .margin_start(6)
            .height_request(ROW_HEIGHT)
            .build();
        label.add_css_class("numeric");
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(Some(&label));
        }
    });
    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let line = item.item().and_downcast::<gtk::StringObject>();
        let label = item.child().and_downcast::<gtk::Label>();
        if let (Some(line), Some(label)) = (line, label) {
            label.set_label(&line.string());
        }
    });
    let model = gtk::NoSelection::new(Some(gtk::StringList::new(&lines)));
    gtk::ScrolledWindow::builder()
        .child(&gtk::ListView::new(Some(model), Some(factory)))
        // The list itself only asks for the height of a few rows.
        .height_request(ROW_HEIGHT * rows + 12)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_is_in_the_trash() {
        assert!(!in_immich_text(0).contains("trash"));
        assert!(in_immich_text(1).ends_with("One of them is in Immich’s trash."));
        assert!(in_immich_text(3).ends_with("3 of them are in Immich’s trash."));
    }
}
