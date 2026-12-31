//! The page of a folder to import from.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use adw::{gio, glib, prelude::*};
use picha_core::{
    CancellationToken,
    database::{Database, DatabaseError, Source},
    exiftool::Exiftool,
    scan::MediaFile,
    source::{self, SourceFile},
};
use relm4::{
    Component, ComponentController, ComponentParts, ComponentSender, Controller, RelmWidgetExt,
    adw, gtk,
};

use crate::{
    details::{self, Details, Labels, Locked, Selected},
    file_set::Filter,
    progress::Activity,
    source_files::SourceFiles,
    sources::{self, SourceRow},
    specials::{self, Labelled},
    toast, viewer,
};

pub struct SourcePage {
    /// `None` until a source is chosen.
    row: Option<SourceRow>,
    /// Where files are imported to. `None` if the settings can't be read.
    import_folder: Option<PathBuf>,
    /// Offers to upload after the import. Only enabled while a sync could be started.
    import_and_upload: gio::SimpleAction,
    /// Looks for files that are in Immich already.
    compare: gio::SimpleAction,
    activity: Activity,
    files: SourceFiles,
    /// The selected files, as the panel was last told.
    shown: Vec<MediaFile>,
    /// The panel about the selected files.
    details: Controller<Details>,
    /// Stops the search for special videos that was started last.
    labelling: CancellationToken,
    /// Whether `files` has been filled since the page was opened.
    is_loaded: bool,
    /// How many files to upload the import that ended while the page was open has brought in, until something else is done.
    to_review: usize,
    /// The filter that a job has moved files to, from when it ends until the list has been read again.
    settling: Option<Filter>,
}

#[derive(Debug)]
pub enum Input {
    /// The page is about to be opened, so it starts afresh.
    Opening,
    Show {
        row: SourceRow,
        import_folder: Option<PathBuf>,
        /// Whether a sync could be started now.
        can_sync: bool,
        activity: Activity,
    },
    /// Look at what is in the source again.
    Reload,
    /// This file has been imported, or had been already.
    Imported(PathBuf),
    /// An import from this source has ended.
    Ended {
        /// How many files to upload it has brought in.
        for_upload: usize,
        /// The filter that shows what it dealt with.
        filter: Filter,
    },
    /// Other files may have been selected, or none.
    Selected,
    /// Open the file at this position in the list in the viewer.
    View(u32),
    /// Open the selected file in the viewer.
    ViewSelected,
    /// The same, with the map and charts of a video.
    ViewMap,
    /// Select this file and scroll to it, as the viewer showed it last.
    Reveal(PathBuf),
    /// Close the details.
    Unselect,
    /// A filter was chosen.
    Filter(Filter),
    /// The button was clicked, or the item in its menu.
    Import(After),
    /// Look for files that are in Immich already.
    Compare,
    /// What the selected file was matched with in Immich is another photo.
    RejectMatch,
    /// Don't import the selected files, now or later.
    Decline,
    /// Import those of the selected files that weren't to be imported.
    ImportDeclined,
}

/// What to do once an import has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    Nothing,
    /// Upload what is new, unless that includes photos without a location.
    Upload,
}

#[derive(Debug)]
pub enum Output {
    /// Import from this source.
    Import(Source, After),
    /// Show which of the new files in this source are in Immich already.
    Compare(Source),
    /// Import this file of a source, which was matched with another photo by mistake.
    ImportRejected(Source, PathBuf),
    /// Don't import these files of a source, now or later.
    Decline(Source, HashSet<PathBuf>),
    /// Import these files of a source after all.
    ImportDeclined(Source, HashSet<PathBuf>),
    /// Stop the import that is running.
    Cancel,
    /// Show the new files in the library.
    Review,
    /// Open the viewer.
    View(viewer::Init),
}

#[derive(Debug)]
pub enum CommandOutput {
    /// What was found in the source with this folder.
    Loaded {
        folder: PathBuf,
        result: Result<Vec<SourceFile>, DatabaseError>,
    },
    /// What to write on these videos.
    Labelled(Labelled),
    /// The match of this file was rejected, or not.
    Rejected(Source, PathBuf, Result<(), DatabaseError>),
}

#[relm4::component(pub)]
impl Component for SourcePage {
    type Init = Exiftool;
    type Input = Input;
    type Output = Output;
    type CommandOutput = CommandOutput;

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

                // A row of buttons of which one is always chosen.
                #[name = "filters"]
                pack_start = &adw::ToggleGroup {
                    add_css_class: "filters",
                    #[watch]
                    set_visible: model.is_available() && !model.files.is_empty(),
                    add = adw::Toggle {
                        set_name: Some(Filter::All.name()),
                        set_label: Some("All"),
                    },
                    add = adw::Toggle {
                        set_name: Some(Filter::New.name()),
                        set_label: Some("New"),
                    },
                    add = adw::Toggle {
                        set_name: Some(Filter::Done.name()),
                        set_label: Some("Imported"),
                    },
                    // Without this, showing the filter would count as choosing it.
                    #[watch]
                    #[block_signal(filter_chosen)]
                    set_active_name: Some(model.files.filter().name()),
                    connect_active_name_notify[sender] => move |group| {
                        let name = group.active_name();
                        if let Some(filter) = name.and_then(|name| Filter::from_name(&name)) {
                            sender.input(Input::Filter(filter));
                        }
                    } @filter_chosen,
                },

                // A button with a second one beside it, which opens a menu.
                pack_end = &adw::SplitButton {
                    set_dropdown_tooltip: "More Ways to Import",
                    set_menu_model: Some(&import_menu),
                    #[watch]
                    set_label: &model.import_label(),
                    add_css_class: "suggested-action",
                    #[watch]
                    set_visible: !model.activity.is_here() && (model.to_review == 0 || model.files.new_files() > 0),
                    #[watch]
                    set_sensitive: model.can_import(),
                    #[watch]
                    set_tooltip_text: model.import_hint(),
                    connect_clicked => Input::Import(After::Nothing),
                },

                pack_end = &gtk::Button {
                    set_tooltip_text: Some("Show the new files in the library"),
                    // Beside the button to import the rest, that one stands out.
                    #[watch]
                    set_class_active: ("suggested-action", model.files.new_files() == 0),
                    #[watch]
                    set_label: &format!("Review {}", model.to_review),
                    #[watch]
                    set_visible: !model.activity.is_here() && model.to_review > 0,
                    connect_clicked[sender] => move |_| {
                        // Only fails if the window has been closed.
                        let _ = sender.output(Output::Review);
                    },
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

            gtk::Box {
                set_orientation: gtk::Orientation::Vertical,

                // This isn't a top bar, as the header bar gets lower if there is more than one.
                gtk::ProgressBar {
                    // Makes it thin, without rounded ends.
                    add_css_class: "osd",
                    #[watch]
                    set_visible: model.activity.is_here(),
                    #[watch]
                    set_fraction: model.activity.fraction(),
                },

                // Tells its breakpoints how wide it is.
                #[name = "bin"]
                adw::BreakpointBin {
                    set_vexpand: true,
                    // Has to be given, as the breakpoints decide what fits in it.
                    set_size_request: (320, 240),

                    // Content with a panel at one side, which can be hidden.
                    #[wrap(Some)]
                    #[name = "split"]
                    set_child = &adw::OverlaySplitView {
                        set_sidebar_position: gtk::PackType::End,
                        set_min_sidebar_width: 280.0,
                        set_max_sidebar_width: 340.0,
                        set_sidebar: Some(model.details.widget()),
                        // The panel is there for as long as a file is selected.
                        #[watch]
                        set_show_sidebar: model.files.has_selection(),
                        // On top of the files, it can also be hidden by clicking beside it.
                        connect_show_sidebar_notify[sender] => move |split| {
                            if !split.shows_sidebar() {
                                sender.input(Input::Unselect);
                            }
                        },

                        // Shows one of its children at a time.
                        #[wrap(Some)]
                        set_content = &gtk::Stack {
                            add_named[Some("loading")] = &adw::Spinner {},

                            // A centred icon, title and description that fill the page.
                            add_named[Some("message")] = &adw::StatusPage {
                                #[watch]
                                set_icon_name: Some(model.message().icon),
                                #[watch]
                                set_title: model.message().title,
                                #[watch]
                                set_description: Some(model.message().text),
                            },

                            add_named[Some("files")] = &gtk::Box {
                                set_orientation: gtk::Orientation::Vertical,
                                set_spacing: 12,
                                set_margin_all: 18,

                                gtk::Label {
                                    set_xalign: 1.0,
                                    set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                                    add_css_class: "dim-label",
                                    #[watch]
                                    set_label: &model.destination(),
                                },

                                // Adds scroll bars when its content is too big.
                                gtk::ScrolledWindow {
                                    set_vexpand: true,
                                    // Rounds the corners of what is inside too.
                                    set_overflow: gtk::Overflow::Hidden,
                                    add_css_class: "card",

                                    // Only has widgets for the files on screen and just outside it, and reuses them when scrolling.
                                    #[local_ref]
                                    list -> gtk::ListView {
                                        set_show_separators: true,
                                        // Drag from the empty part of a row to select those in a rectangle.
                                        set_enable_rubberband: true,
                                    },
                                },
                            },

                            // Last, as the children have to be there first.
                            #[watch]
                            set_visible_child_name: model.view(),
                        },
                    },
                },
            },
        }
    }

    /// Runs at the end of each update of the widgets.
    fn post_view() {
        let can_compare = model.can_import() || model.can_copy_matches();
        model.compare.set_enabled(can_compare);

        // The last filter is only there while it is of use.
        let name = Filter::LeftOut.name();
        let is_needed = model.files.filter() == Filter::LeftOut || model.files.declined_files() > 0;
        match widgets.filters.toggle_by_name(name) {
            Some(toggle) if !is_needed => widgets.filters.remove(&toggle),
            None if is_needed => {
                let toggle = adw::Toggle::builder()
                    .name(name)
                    .label("Not Imported")
                    .tooltip("Files that you chose not to import")
                    .build();
                widgets.filters.add(toggle);
            }
            _ => {}
        }
    }

    fn init(
        exiftool: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let files = SourceFiles::new();
        files.connect_selected({
            let sender = sender.clone();
            move || sender.input(Input::Selected)
        });
        files.connect_open({
            let sender = sender.clone();
            move |position| sender.input(Input::View(position))
        });
        let labels = Labels {
            title: "Library",
            done: "Imported",
            matched: "Not imported, as Immich has another version",
            not_done: "Not imported yet",
            can_edit: false,
        };
        let details = Details::builder().launch((labels, exiftool)).forward(
            sender.input_sender(),
            |output| match output {
                details::Output::RejectMatch => Input::RejectMatch,
                details::Output::Decline => Input::Decline,
                details::Output::ImportDeclined => Input::ImportDeclined,
                details::Output::View => Input::ViewSelected,
                details::Output::ViewMap => Input::ViewMap,
                // It has no buttons for the others.
                details::Output::Close
                | details::Output::ShiftTime
                | details::Output::Geotag
                | details::Output::Upload
                | details::Output::GoTo(_)
                | details::Output::LeaveOut
                | details::Output::IncludeInUploads
                | details::Output::Trash => Input::Unselect,
            },
        );
        // The item in the menu finds the action by its name, with the name of the group in front.
        let import_and_upload = gio::SimpleAction::new("import-and-upload", None);
        import_and_upload.connect_activate({
            let sender = sender.clone();
            move |_, _| sender.input(Input::Import(After::Upload))
        });
        let compare = gio::SimpleAction::new("compare", None);
        compare.connect_activate({
            let sender = sender.clone();
            move |_, _| sender.input(Input::Compare)
        });
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&import_and_upload);
        actions.add_action(&compare);
        root.insert_action_group("source", Some(&actions));
        let import_menu = gio::Menu::new();
        // Sections are drawn with a line between them.
        for (label, action) in [
            ("Compare with Immich…", "source.compare"),
            ("Import and Upload", "source.import-and-upload"),
        ] {
            let section = gio::Menu::new();
            section.append(Some(label), Some(action));
            import_menu.append_section(None, &section);
        }

        let model = SourcePage {
            import_and_upload,
            compare,
            row: None,
            import_folder: None,
            activity: Activity::Idle,
            files,
            shown: Vec::new(),
            details,
            labelling: CancellationToken::new(),
            is_loaded: false,
            to_review: 0,
            settling: None,
        };
        let list = model.files.view();
        let widgets = view_output!();
        details::overlay_when_narrow(&widgets.bin, &widgets.split);
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        match input {
            Input::Opening => {
                self.row = None;
                self.is_loaded = false;
                self.to_review = 0;
                self.settling = None;
                self.files.clear();
                self.labelling.cancel();
            }
            Input::Show {
                row,
                import_folder,
                can_sync,
                activity,
            } => {
                self.import_and_upload.set_enabled(can_sync);
                let was_available = self.is_available();
                self.row = Some(row);
                self.import_folder = import_folder;
                self.activity = activity;
                if self.activity.is_here() {
                    self.to_review = 0;
                }
                if !was_available {
                    self.load(&sender);
                }
                self.update_locked();
            }
            Input::Reload => self.load(&sender),
            Input::Imported(path) => {
                self.files.mark_imported(&path);
                self.details.emit(details::Input::Refresh);
            }
            Input::Selected => self.show_selected(),
            Input::View(position) => view(self.files.to_view(position), &sender),
            Input::ViewSelected => view(self.files.selected_to_view(), &sender),
            Input::ViewMap => {
                let files = self.files.selected_to_view();
                view(files.map(viewer::Init::with_map), &sender);
            }
            Input::Reveal(path) => self.files.reveal(&path),
            Input::Unselect => self.files.unselect(),
            Input::Ended { for_upload, filter } => {
                self.to_review = for_upload;
                self.settling = Some(filter);
            }
            Input::Filter(filter) => self.files.set_filter(filter),
            Input::Import(after) => {
                if let Some(row) = &self.row {
                    // Only fails if the window has been closed.
                    let _ = sender.output(Output::Import(row.source.clone(), after));
                }
            }
            Input::RejectMatch => self.reject_match(&sender),
            Input::Decline => {
                if let Some(row) = &self.row {
                    let files = self.selected_new().collect();
                    // Only fails if the window has been closed.
                    let _ = sender.output(Output::Decline(row.source.clone(), files));
                }
            }
            Input::ImportDeclined => {
                if let Some(row) = &self.row {
                    let files = self.selected_declined().collect();
                    // Only fails if the window has been closed.
                    let _ = sender.output(Output::ImportDeclined(row.source.clone(), files));
                }
            }
            Input::Compare => {
                if let Some(row) = &self.row {
                    // Only fails if the window has been closed.
                    let _ = sender.output(Output::Compare(row.source.clone()));
                }
            }
        }
    }

    fn update_cmd(
        &mut self,
        output: CommandOutput,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        let (folder, result) = match output {
            CommandOutput::Loaded { folder, result } => (folder, result),
            CommandOutput::Labelled(labelled) => {
                for (path, label) in labelled {
                    self.files.set_label(&path, label);
                }
                return;
            }
            CommandOutput::Rejected(source, path, Ok(())) => {
                self.load(&sender);
                // Only fails if the window has been closed.
                let _ = sender.output(Output::ImportRejected(source, path));
                return;
            }
            CommandOutput::Rejected(_, _, Err(error)) => {
                toast::show_error(error);
                return;
            }
        };
        // Another source may have been opened since.
        if self
            .row
            .as_ref()
            .is_none_or(|row| row.source.folder != folder)
        {
            return;
        }
        match result {
            Ok(files) => {
                self.files.show(files);
                self.label(folder, &sender);
            }
            Err(error) => toast::show_error(error),
        }
        self.details.emit(details::Input::Refresh);
        self.update_locked();
        if !self.is_loaded {
            self.is_loaded = true;
            self.files.reset_filter();
        } else if let Some(next) = self.settling.take() {
            self.files.settle(next);
        }
    }
}

impl SourcePage {
    /// Tells the panel which files are selected, if that has changed.
    fn show_selected(&mut self) {
        let mut selected = self.files.selected();
        let files: Vec<_> = selected.iter().map(|one| one.file.clone()).collect();
        if files == self.shown {
            return;
        }
        self.details.emit(if selected.len() > 1 {
            let size = files.iter().map(|file| file.size).sum();
            details::Input::ShowSeveral(files.len(), size)
        } else {
            details::Input::Show(selected.pop())
        });
        self.shown = files;
        self.update_locked();
    }

    /// Tells the panel what can be done with the selected files.
    fn update_locked(&self) {
        self.details.emit(details::Input::Locked(Locked {
            can_decline: self.selected_new().count(),
            declined: self.selected_declined().count(),
            is_busy: !self.is_ready(),
            ..Locked::default()
        }));
    }

    /// The selected files that count as new.
    fn selected_new(&self) -> impl Iterator<Item = PathBuf> {
        let selected = self.files.selected().into_iter();
        let is_new = |one: &Selected| !one.is_done.value() && one.withheld.value().is_empty();
        selected.filter(is_new).map(|one| one.file.path)
    }

    /// The selected files that the user chose not to import.
    fn selected_declined(&self) -> impl Iterator<Item = PathBuf> {
        let selected = self.files.selected().into_iter();
        let is_declined = |one: &Selected| !one.withheld.value().is_empty();
        selected.filter(is_declined).map(|one| one.file.path)
    }

    fn reject_match(&self, sender: &ComponentSender<Self>) {
        let (Some(row), [file]) = (&self.row, self.shown.as_slice()) else {
            return;
        };
        let source = row.source.clone();
        let files = [file.clone()];
        sender.spawn_oneshot_command(move || {
            let result = sources::override_records(&source.folder, &files, Database::reject_match);
            let [file] = files;
            CommandOutput::Rejected(source, file.path, result)
        });
    }

    /// Lists the files in the background, if the source is there.
    fn load(&self, sender: &ComponentSender<Self>) {
        let Some(row) = self.row.as_ref().filter(|row| row.is_available) else {
            return;
        };
        let folder = row.source.folder.clone();
        sender.spawn_oneshot_command(move || {
            let result =
                Database::open_default().and_then(|database| source::list(&database, &folder));
            CommandOutput::Loaded { folder, result }
        });
    }

    /// Finds out in the background what to write on the videos.
    fn label(&mut self, folder: PathBuf, sender: &ComponentSender<Self>) {
        self.labelling.cancel();
        self.labelling = CancellationToken::new();
        let cancel = self.labelling.clone();
        let files = self.files.files();
        sender.spawn_command(move |output| {
            specials::find_labels(&folder, &files, &cancel, |labelled| {
                output.send(CommandOutput::Labelled(labelled)).is_ok()
            });
        });
    }

    fn name(&self) -> &str {
        self.row.as_ref().map_or("", |row| &row.source.name)
    }

    /// What the import is doing, or how many files there are, or else the folder.
    fn subtitle(&self) -> String {
        if let Some(status) = self.activity.status() {
            return status.to_owned();
        }
        if self.is_available() && !self.files.is_empty() {
            return counts(self.files.len(), self.files.new_files());
        }
        self.row
            .as_ref()
            .map_or_default(|row| short_path(&row.source.folder, &glib::home_dir()))
    }

    fn is_available(&self) -> bool {
        self.row.as_ref().is_some_and(|row| row.is_available)
    }

    /// Says where files are imported to.
    fn destination(&self) -> String {
        match &self.import_folder {
            Some(folder) => format!("Goes to {}", short_path(folder, &glib::home_dir())),
            None => "There is no folder to import to. Choose one in the preferences.".to_owned(),
        }
    }

    fn can_import(&self) -> bool {
        self.is_ready() && self.files.new_files() > 0
    }

    /// Why nothing can be imported now, if that is only for another job.
    fn import_hint(&self) -> Option<&'static str> {
        let is_waiting = self.activity == Activity::Elsewhere
            && self.is_available()
            && self.files.new_files() > 0;
        is_waiting.then_some("Available once the current job is done")
    }

    /// Whether there are files that were left in the source, as Immich has another version of them.
    fn can_copy_matches(&self) -> bool {
        self.is_ready() && self.files.uncopied_files() > 0
    }

    fn is_ready(&self) -> bool {
        self.import_folder.is_some() && self.is_available() && self.activity == Activity::Idle
    }

    fn import_label(&self) -> String {
        match self.files.new_files() {
            new if new > 0 && self.is_available() => format!("Import {new}"),
            _ => "Import".to_owned(),
        }
    }

    /// The name of the child to show below the title bar.
    fn view(&self) -> &'static str {
        if !self.is_available() {
            "message"
        } else if !self.is_loaded {
            "loading"
        } else if self.files.shows_nothing() {
            "message"
        } else {
            "files"
        }
    }

    /// What to say when there are no files to show.
    fn message(&self) -> Message {
        if !self.is_available() {
            return Message {
                icon: "folder-symbolic",
                title: "Not Connected",
                text: "Connect it to see its files and import from it.",
            };
        }
        if self.files.is_empty() {
            return Message {
                icon: "folder-symbolic",
                title: "No Photos or Videos",
                text: "There is nothing to import in this folder.",
            };
        }
        match self.files.filter() {
            Filter::Done => Message {
                icon: "folder-download-symbolic",
                title: "Nothing Imported Yet",
                text: "Files get here once you import them.",
            },
            Filter::LeftOut => Message {
                icon: "object-select-symbolic",
                title: "Nothing Left Out",
                text: "Files get here if you choose not to import them.",
            },
            _ if self.files.declined_files() > 0 => Message {
                icon: "object-select-symbolic",
                title: "Nothing New to Import",
                text: "Some files are here that you chose not to import. They are under Not Imported.",
            },
            _ => Message {
                icon: "object-select-symbolic",
                title: "Nothing New to Import",
                text: "Everything here has been imported.",
            },
        }
    }
}

struct Message {
    icon: &'static str,
    title: &'static str,
    text: &'static str,
}

/// Opens the viewer, if there is anything to view.
fn view(files: Option<viewer::Init>, sender: &ComponentSender<SourcePage>) {
    if let Some(files) = files {
        // Only fails if the window has been closed.
        let _ = sender.output(Output::View(files));
    }
}

fn counts(files: usize, new: usize) -> String {
    let files = if files == 1 {
        "1 file".to_owned()
    } else {
        format!("{files} files")
    };
    match new {
        0 => format!("{files} · nothing new"),
        _ => format!("{files} · {new} new"),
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
    fn counts_files() {
        assert_eq!(counts(412, 386), "412 files · 386 new");
        assert_eq!(counts(1, 0), "1 file · nothing new");
    }
}
