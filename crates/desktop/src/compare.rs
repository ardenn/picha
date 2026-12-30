//! The dialog that comes before an import: which files are in Immich already, and what to do with them.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

use adw::prelude::*;
use anyhow::Context;
use picha_core::{
    ServerId,
    compare::{self, Comparison},
    database::{Database, Source},
    immich::Client,
    import::Compared,
    local_time::{self, Recorded},
    scan::MediaFile,
    source,
};
use relm4::{Component, ComponentParts, ComponentSender, RelmWidgetExt, Sender, adw, gtk};

use crate::{progress::capitalised, source_files::date, source_page::After};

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
    server: Option<(ServerId, Client)>,
    /// The files that it is about, if not all.
    only: Option<HashSet<PathBuf>>,
    state: State,
    /// Copies what is in Immich as well.
    copies_matches: bool,
    for_passed_over: Choice,
    for_new: Choice,
}

/// What to do with a group of files that Immich doesn't have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Import,
    /// Import them, but keep them out of uploads.
    LeaveOut,
    /// Leave them in the source, now and later.
    Decline,
}

impl Choice {
    /// In the order of the list to choose from.
    const ALL: [Self; 3] = [Self::Import, Self::LeaveOut, Self::Decline];

    fn title(self) -> &'static str {
        match self {
            Self::Import => "Import",
            Self::LeaveOut => "Import, but Don’t Upload",
            Self::Decline => "Don’t Import",
        }
    }

    /// What it means for the files.
    fn text(self) -> &'static str {
        match self {
            Self::Import => "Ready to upload afterwards",
            Self::LeaveOut => "Shown under Left Out in the library",
            Self::Decline => "Read once, so that they don’t count as new again",
        }
    }

    fn position(self) -> u32 {
        let position = Self::ALL.iter().position(|choice| *choice == self);
        position
            .and_then(|position| u32::try_from(position).ok())
            .unwrap_or_default()
    }

    fn at(position: u32) -> Self {
        let position = usize::try_from(position).unwrap_or_default();
        Self::ALL.get(position).copied().unwrap_or(Self::Import)
    }
}

enum State {
    /// This many files have been read, of so many.
    Looking(usize, usize),
    Failed(String),
    Found(Found),
}

/// What there is to ask about.
#[derive(Debug, Default)]
pub struct Found {
    comparison: Comparison,
    /// Files that an earlier comparison found in Immich, and that weren't copied.
    known: Vec<MediaFile>,
}

impl Found {
    /// The files that Immich has another version of.
    fn matches(&self) -> impl Iterator<Item = &MediaFile> {
        let matches = self.comparison.in_immich.iter().map(|one| &one.file);
        matches.chain(&self.known)
    }

    fn match_count(&self) -> usize {
        self.comparison.in_immich.len() + self.known.len()
    }
}

pub struct Init {
    pub source: Source,
    pub after: After,
    pub is_asked_for: bool,
    /// Import just these files, if given, even if the user chose not to before.
    pub only: Option<HashSet<PathBuf>>,
    /// `None` if there is no connection to a server.
    pub server: Option<(ServerId, Client)>,
    pub window: adw::ApplicationWindow,
}

#[derive(Debug)]
pub enum Input {
    CopyMatches(bool),
    ForPassedOver(Choice),
    ForNew(Choice),
    /// Compare once more, after that failed.
    TryAgain,
    Import,
}

#[derive(Debug)]
pub enum Output {
    Import(Source, After, Box<Compared>),
    /// The dialog was closed, with or without an import.
    Closed,
}

#[derive(Debug)]
pub enum CommandOutput {
    /// It is taking a while.
    Waited,
    Read(usize, usize),
    Compared(anyhow::Result<Found>),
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
                        set_visible: model.has_import(),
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

                        #[wrap(Some)]
                        set_child = &gtk::Button {
                            set_label: "Try Again",
                            set_halign: gtk::Align::Center,
                            add_css_class: "pill",
                            #[watch]
                            set_visible: model.can_try_again(),
                            connect_clicked => Input::TryAgain,
                        },
                    },

                    // A scrolling page of `PreferencesGroup`s.
                    add_named[Some("found")] = &adw::PreferencesPage {
                        // A titled list of rows, drawn as one rounded box.
                        add = &adw::PreferencesGroup {
                            #[watch]
                            set_title: &format!("{} Already in Immich", model.found().match_count()),
                            #[watch]
                            set_description: Some(&in_immich_text(model.found().comparison.in_bin)),

                            // A row with a switch.
                            adw::SwitchRow {
                                set_title: "Import Them Too",
                                #[watch]
                                set_subtitle: &format!(
                                    "{} · won’t be uploaded again",
                                    size(model.found().matches()),
                                ),
                                set_active: model.copies_matches,
                                connect_active_notify[sender] => move |row| {
                                    sender.input(Input::CopyMatches(row.is_active()));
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
                            set_visible: !model.found().comparison.passed_over.is_empty(),
                            #[watch]
                            set_title: &format!("{} Passed Over", model.found().comparison.passed_over.len()),
                            set_description: Some(
                                "Not in Immich, though later files are. You may have left them out on purpose.",
                            ),

                            // A row with a list to choose from.
                            adw::ComboRow {
                                set_title: "What to Do",
                                #[watch]
                                set_subtitle: &choice_text(
                                    model.for_passed_over,
                                    &model.found().comparison.passed_over,
                                ),
                                set_model: Some(&choices()),
                                set_selected: model.for_passed_over.position(),
                                connect_selected_notify[sender] => move |row| {
                                    sender.input(Input::ForPassedOver(Choice::at(row.selected())));
                                },
                            },
                            #[name = "passed_over"]
                            adw::ExpanderRow {
                                set_title: "Show Files",
                            },
                        },

                        add = &adw::PreferencesGroup {
                            #[watch]
                            set_visible: !model.found().comparison.new.is_empty(),
                            #[watch]
                            set_title: &format!("{} New", model.found().comparison.new.len()),
                            set_description: Some(
                                "May include files you renamed, or whose time you corrected, before uploading them.",
                            ),

                            adw::ComboRow {
                                set_title: "What to Do",
                                #[watch]
                                set_subtitle: &choice_text(model.for_new, &model.found().comparison.new),
                                set_model: Some(&choices()),
                                set_selected: model.for_new.position(),
                                connect_selected_notify[sender] => move |row| {
                                    sender.input(Input::ForNew(Choice::at(row.selected())));
                                },
                            },
                            #[name = "new"]
                            adw::ExpanderRow {
                                set_title: "Show Files",
                            },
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
            server: init.server,
            only: init.only,
            state: State::Looking(0, 0),
            copies_matches: false,
            for_passed_over: Choice::LeaveOut,
            for_new: Choice::Import,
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
        model.start(&sender);
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::CopyMatches(copies_matches) => self.copies_matches = copies_matches,
            Input::ForPassedOver(choice) => self.for_passed_over = choice,
            Input::ForNew(choice) => self.for_new = choice,
            Input::TryAgain => {
                self.state = State::Looking(0, 0);
                self.start(&sender);
            }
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
                self.state = State::Failed(capitalised(&format!("{error:#}")));
                root.present(Some(&self.window));
            }
            CommandOutput::Compared(Ok(found)) => {
                let is_empty = found.match_count() == 0;
                widgets.in_immich.add_row(&file_list(found.matches()));
                let passed_over = found.comparison.passed_over.iter();
                widgets.passed_over.add_row(&file_list(passed_over));
                widgets.new.add_row(&file_list(found.comparison.new.iter()));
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
    /// Starts to look for the files in Immich.
    fn start(&self, sender: &ComponentSender<Self>) {
        let folder = self.source.folder.clone();
        let client = self.server.as_ref().map(|(_, client)| client.clone());
        let with_known = self.is_asked_for;
        let only = self.only.clone();
        sender.command(move |output, shutdown| {
            shutdown
                .register(async move {
                    let result = look(client, folder, only, with_known, &output).await;
                    // Only fails if the dialog is gone.
                    let _ = output.send(CommandOutput::Compared(result));
                })
                .drop_on_shutdown()
        });
    }

    fn can_try_again(&self) -> bool {
        matches!(self.state, State::Failed(_)) && self.server.is_some()
    }

    /// What was found, or nothing until then.
    fn found(&self) -> &Found {
        static NOTHING: Found = Found {
            comparison: Comparison {
                in_immich: Vec::new(),
                in_bin: 0,
                passed_over: Vec::new(),
                new: Vec::new(),
            },
            known: Vec::new(),
        };
        match &self.state {
            State::Found(found) => found,
            State::Looking(..) | State::Failed(_) => &NOTHING,
        }
    }

    fn import(&self, sender: &ComponentSender<Self>, root: &adw::Dialog) {
        let output = Output::Import(self.source.clone(), self.after, Box::new(self.choices()));
        // Only fails if the window has been closed.
        let _ = sender.output(output);
        // It isn't open if there was nothing to ask.
        if root.parent().is_some() {
            root.close();
        }
    }

    fn choices(&self) -> Compared {
        let found = self.found();
        let path = |file: &MediaFile| file.path.clone();
        let matches = found.comparison.in_immich.iter();
        let asset_ids = matches.map(|one| (path(&one.file), one.asset_id.clone()));
        let copies = found.matches().filter(|_| self.copies_matches);
        let mut compared = Compared {
            matches: self
                .server
                .as_ref()
                .map(|(id, _)| (id.clone(), asset_ids.collect())),
            copies: copies.map(path).collect(),
            only: self.only.clone(),
            ..Compared::default()
        };
        let passed_over = found.comparison.passed_over.iter().map(path);
        match self.for_passed_over {
            Choice::Import => {}
            Choice::LeaveOut => compared.passed_over.extend(passed_over),
            Choice::Decline => compared.declined.extend(passed_over),
        }
        let new = found.comparison.new.iter().map(path);
        match self.for_new {
            Choice::Import => {}
            Choice::LeaveOut => compared.left_out.extend(new),
            Choice::Decline => compared.declined.extend(new),
        }
        compared
    }

    /// Whether an import has anything to do.
    fn has_import(&self) -> bool {
        match &self.state {
            State::Looking(..) => false,
            State::Failed(_) => true,
            State::Found(Found { comparison, .. }) => {
                let groups = [&comparison.passed_over, &comparison.new];
                self.copies_matches && self.copy_count() > 0
                    || !comparison.in_immich.is_empty()
                    || groups.iter().any(|group| !group.is_empty())
            }
        }
    }

    /// How many files an import would copy.
    fn copy_count(&self) -> usize {
        let found = self.found();
        let matches = if self.copies_matches {
            found.match_count()
        } else {
            0
        };
        let groups = [
            (self.for_passed_over, &found.comparison.passed_over),
            (self.for_new, &found.comparison.new),
        ];
        let copied = groups
            .iter()
            .filter(|(choice, _)| *choice != Choice::Decline);
        copied.map(|(_, files)| files.len()).sum::<usize>() + matches
    }

    fn import_label(&self) -> String {
        if matches!(self.state, State::Failed(_)) {
            return "Import Anyway".to_owned();
        }
        match self.copy_count() {
            // They are still remembered, so that they no longer count as new.
            0 => "Skip All".to_owned(),
            count => format!("Import {count}"),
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
            State::Found(found) if found.match_count() > 0 => "found",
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

/// Reads when the new files in `folder` were taken, and looks them up. `with_known` also lists what an earlier comparison
/// found.
async fn look(
    client: Option<Client>,
    folder: PathBuf,
    only: Option<HashSet<PathBuf>>,
    with_known: bool,
    output: &Sender<CommandOutput>,
) -> anyhow::Result<Found> {
    let client = client.context("There is no connection to Immich.")?;
    let output = output.clone();
    let files =
        relm4::spawn_blocking(move || read_files(&folder, only.as_ref(), &output)).await??;
    let mut comparison = match compare::compare(&client, files.new).await {
        Err(error) if error.is_forbidden() => {
            anyhow::bail!("The API key needs the permission asset.read.")
        }
        result => result?,
    };
    comparison.new.extend(files.rejected);
    let known = if with_known { files.known } else { Vec::new() };
    Ok(Found { comparison, known })
}

/// The files in a source that an import could copy.
struct Files {
    new: Vec<(MediaFile, Recorded)>,
    /// New files that aren't what they were matched with in Immich, so there is no use in looking them up again.
    rejected: Vec<MediaFile>,
    /// Files that weren't copied before, as Immich has another version of them.
    known: Vec<MediaFile>,
}

/// Reads when each new file in `folder` was taken, or each that is in `only`. Stops early once nobody listens to `output`.
fn read_files(
    folder: &Path,
    only: Option<&HashSet<PathBuf>>,
    output: &Sender<CommandOutput>,
) -> anyhow::Result<Files> {
    let database = Database::open_default()?;
    let (mut new, mut rejected, mut known) = (Vec::new(), Vec::new(), Vec::new());
    for listed in source::list(&database, folder)? {
        let is_wanted = only.map_or(!listed.is_declined, |only| only.contains(&listed.file.path));
        if !is_wanted {
            continue;
        }
        let checksum = database.saved_checksum(folder, &listed.file)?;
        if listed.is_imported {
            known.extend(listed.is_uncopied.then_some(listed.file));
        } else if let Some(checksum) = checksum
            && database.is_match_rejected(&checksum)?
        {
            rejected.push(listed.file);
        } else {
            new.push(listed.file);
        }
    }
    let mut times = HashMap::new();
    local_time::read(&database, folder, &new, |batch| {
        let batch = batch.into_iter();
        times.extend(batch.map(|(file, recorded)| (&file.path, recorded)));
        let event = CommandOutput::Read(times.len(), new.len());
        output.send(event).is_ok()
    })?;
    let mut with_time =
        |file: &MediaFile| (file.clone(), times.remove(&file.path).unwrap_or_default());
    Ok(Files {
        new: new.iter().map(&mut with_time).collect(),
        rejected,
        known,
    })
}

/// The list to choose from for a group of files.
fn choices() -> gtk::StringList {
    gtk::StringList::new(&Choice::ALL.map(Choice::title))
}

/// How large a group of files is, and what the choice for it means.
fn choice_text(choice: Choice, files: &[MediaFile]) -> String {
    format!("{} · {}", size(files.iter()), choice.text())
}

fn size<'a>(files: impl Iterator<Item = &'a MediaFile>) -> String {
    adw::glib::format_size(files.map(|file| file.size).sum()).to_string()
}

fn in_immich_text(in_bin: usize) -> String {
    let text = "Found by their name and time.";
    match in_bin {
        0 => text.to_owned(),
        1 => format!("{text} One is in the trash."),
        _ => format!("{text} {in_bin} are in the trash."),
    }
}

/// A list of names and dates that scrolls. It only has widgets for the rows on screen, as there can be thousands.
fn file_list<'a>(files: impl Iterator<Item = &'a MediaFile>) -> gtk::ScrolledWindow {
    let lines: Vec<String> = files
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
    fn finds_a_choice_by_its_position() {
        for choice in Choice::ALL {
            assert_eq!(Choice::at(choice.position()), choice);
        }
        assert_eq!(Choice::at(gtk::INVALID_LIST_POSITION), Choice::Import);
    }

    #[test]
    fn says_what_is_in_the_trash() {
        assert!(!in_immich_text(0).contains("trash"));
        assert!(in_immich_text(1).ends_with("One is in the trash."));
        assert!(in_immich_text(3).ends_with("3 are in the trash."));
    }
}
