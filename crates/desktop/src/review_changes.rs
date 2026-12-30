//! The dialog that shows what would change in each file. Metadata is only written from here.

use std::path::PathBuf;

use adw::{glib, prelude::*};
use picha_core::{edit::PlannedEdit, media::MediaKind, metadata::Location};
use relm4::{
    Component, ComponentParts, ComponentSender, FactorySender, adw, gtk,
    prelude::{DynamicIndex, FactoryComponent, FactoryVecDeque},
};

use crate::{
    details::{coordinates, items},
    shift_time::write_taken,
    thumbnails::Thumbnails,
};

/// Every row is a set of widgets that stays in memory.
const MAX_ROWS: usize = 100;

/// Videos that are larger than this together take long enough to say so.
const LARGE: u64 = 1_000_000_000;

pub struct ReviewChanges {
    title: String,
    /// The files with something to change.
    edits: Vec<PlannedEdit>,
    /// The same, for the other halves of pairs.
    paired: Vec<PlannedEdit>,
    with_paired: bool,
    /// How many of the files that were asked for have nothing to change.
    unchanged: usize,
    /// The import folder.
    folder: PathBuf,
    thumbnails: Thumbnails,
    rows: FactoryVecDeque<FileRow>,
}

pub struct Init {
    pub title: String,
    pub edits: Vec<PlannedEdit>,
    /// The other halves of pairs of a raw photo and a JPEG.
    pub paired: Vec<PlannedEdit>,
    /// The import folder.
    pub folder: PathBuf,
    pub thumbnails: Thumbnails,
}

#[derive(Debug)]
pub enum Input {
    WithPaired(bool),
    Write,
    Cancel,
}

#[derive(Debug)]
pub enum Output {
    Write(Vec<PlannedEdit>),
}

#[relm4::component(pub)]
impl Component for ReviewChanges {
    type Init = Init;
    type Input = Input;
    type Output = Output;
    type CommandOutput = ();

    view! {
        // Shown inside the window, over the rest of it.
        adw::Dialog {
            set_title: "Review Changes",
            set_content_width: 720,
            set_content_height: 680,

            #[wrap(Some)]
            set_child = &adw::ToolbarView {
                add_top_bar = &adw::HeaderBar {
                    // The buttons at either end take their place.
                    set_show_start_title_buttons: false,
                    set_show_end_title_buttons: false,

                    #[wrap(Some)]
                    set_title_widget = &adw::WindowTitle {
                        set_title: "Review Changes",
                        set_subtitle: &model.title,
                    },
                    pack_start = &gtk::Button {
                        set_label: "Cancel",
                        connect_clicked => Input::Cancel,
                    },
                    pack_end = &gtk::Button {
                        add_css_class: "suggested-action",
                        #[watch]
                        set_label: &model.write_label(),
                        connect_clicked => Input::Write,
                    },
                },

                // A scrolling page of `PreferencesGroup`s.
                adw::PreferencesPage {
                    // A titled list of rows, drawn as one rounded box.
                    add = &adw::PreferencesGroup {
                        set_title: "Summary",

                        // A list row with a title and subtitle. With this class, the title is small and above the value.
                        adw::ActionRow {
                            set_title: "Changed",
                            add_css_class: "property",
                            #[watch]
                            set_subtitle: &items(model.count()),
                        },
                        adw::ActionRow {
                            set_title: "Large Videos",
                            add_css_class: "property",
                            #[watch]
                            set_visible: model.video_size() > LARGE,
                            #[watch]
                            set_subtitle: &format!(
                                "{} will be written again in full, which can take minutes",
                                glib::format_size(model.video_size())
                            ),
                        },
                        adw::ActionRow {
                            set_title: "Left Unchanged",
                            add_css_class: "property",
                            set_visible: model.unchanged > 0,
                            set_subtitle: &format!("{} with nothing to change", items(model.unchanged)),
                        },
                    },

                    add = &adw::PreferencesGroup {
                        set_visible: !model.paired.is_empty(),

                        // A row with a switch.
                        adw::SwitchRow {
                            set_title: "Also Update Paired Files",
                            set_subtitle: &pairs(model.paired.len()),
                            set_active: model.with_paired,
                            connect_active_notify[sender] => move |row| {
                                sender.input(Input::WithPaired(row.is_active()));
                            },
                        },
                    },

                    #[local_ref]
                    add = rows -> adw::PreferencesGroup {
                        set_title: "Files",
                        #[watch]
                        set_description: Some(&model.shown()),
                    },

                    add = &adw::PreferencesGroup {
                        gtk::Label {
                            set_xalign: 0.0,
                            set_wrap: true,
                            add_css_class: "caption",
                            add_css_class: "dim-label",
                            set_label: "The old values are kept under History in the sidebar, so you can undo \
                                        this until the files are uploaded.",
                        },
                    },
                },
            },
        }
    }

    fn init(init: Init, root: Self::Root, sender: ComponentSender<Self>) -> ComponentParts<Self> {
        let asked = init.edits.len();
        let has_changes = |edit: &PlannedEdit| !edit.tags.is_empty();
        let edits: Vec<_> = init.edits.into_iter().filter(has_changes).collect();
        let paired: Vec<_> = init.paired.into_iter().filter(has_changes).collect();
        let mut model = ReviewChanges {
            title: init.title,
            unchanged: asked - edits.len(),
            edits,
            with_paired: true,
            paired,
            folder: init.folder,
            thumbnails: init.thumbnails,
            rows: FactoryVecDeque::builder()
                .launch(adw::PreferencesGroup::default())
                .detach(),
        };
        model.fill();
        let rows = model.rows.widget();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::WithPaired(with_paired) => {
                self.with_paired = with_paired;
                self.fill();
            }
            Input::Cancel => _ = root.close(),
            Input::Write => {
                let edits = self.chosen().cloned().collect();
                // Only fails if the window has been closed.
                let _ = sender.output(Output::Write(edits));
                root.close();
            }
        }
    }
}

impl ReviewChanges {
    /// The files to change, going by the switch.
    fn chosen(&self) -> impl Iterator<Item = &PlannedEdit> {
        let paired = self.paired.iter().filter(|_| self.with_paired);
        self.edits.iter().chain(paired)
    }

    fn count(&self) -> usize {
        self.chosen().count()
    }

    /// The size of the videos to change, in bytes.
    fn video_size(&self) -> u64 {
        let videos = self
            .chosen()
            .filter(|edit| edit.file.kind == MediaKind::Video);
        videos.map(|edit| edit.file.size).sum()
    }

    fn write_label(&self) -> String {
        match self.count() {
            1 => "Write 1 File".to_owned(),
            count => format!("Write {count} Files"),
        }
    }

    fn shown(&self) -> String {
        match self.count() {
            count if count > MAX_ROWS => format!("Showing {MAX_ROWS} of {count}"),
            _ => String::new(),
        }
    }

    fn fill(&mut self) {
        let rows: Vec<_> = self
            .chosen()
            .take(MAX_ROWS)
            .map(|edit| (edit.clone(), self.folder.clone(), self.thumbnails.clone()))
            .collect();
        self.rows.guard().clear();
        self.rows.extend(rows);
    }
}

fn pairs(count: usize) -> String {
    match count {
        1 => "1 RAW + JPEG pair of which you selected one half".to_owned(),
        _ => format!("{count} RAW + JPEG pairs of which you selected one half"),
    }
}

/// Writes the time and the location before and after, each if it changes.
fn describe(edit: &PlannedEdit) -> String {
    let mut lines = Vec::new();
    let is_relocated = edit.location_before != edit.location_after;
    if edit.before != edit.after || !is_relocated {
        let (before, after) = (write_taken(edit.before), write_taken(edit.after));
        lines.push(format!("{before}  →  {after}"));
    }
    if is_relocated {
        let write = |location: Option<Location>| {
            location.map_or_else(
                || "No location".to_owned(),
                |location| coordinates(location.position),
            )
        };
        let (before, after) = (write(edit.location_before), write(edit.location_after));
        lines.push(format!("{before}  →  {after}"));
    }
    lines.join("\n")
}

/// A file, and what changes in it.
struct FileRow {
    edit: PlannedEdit,
    folder: PathBuf,
    thumbnails: Thumbnails,
    /// Waits for the thumbnail.
    waiting: Option<glib::JoinHandle<()>>,
}

#[relm4::factory]
impl FactoryComponent for FileRow {
    type Init = (PlannedEdit, PathBuf, Thumbnails);
    type Input = ();
    type Output = ();
    type CommandOutput = ();
    type ParentWidget = adw::PreferencesGroup;

    view! {
        adw::ActionRow {
            // Otherwise an `&` in a name would be read as markup.
            set_use_markup: false,
            set_title: &self.edit.file.path.file_name().unwrap_or_default().to_string_lossy(),
            set_subtitle: &describe(&self.edit),
            add_css_class: "numeric",

            #[name = "picture"]
            add_prefix = &gtk::Picture {
                set_size_request: (64, 44),
                set_margin_top: 6,
                set_margin_bottom: 6,
                // Rounds the corners.
                set_overflow: gtk::Overflow::Hidden,
                add_css_class: "card",
                // Fills the space, cutting off what doesn't fit.
                set_content_fit: gtk::ContentFit::Cover,
            },
        }
    }

    fn init_model(
        (edit, folder, thumbnails): Self::Init,
        _index: &DynamicIndex,
        _sender: FactorySender<Self>,
    ) -> Self {
        Self {
            edit,
            folder,
            thumbnails,
            waiting: None,
        }
    }

    fn init_widgets(
        &mut self,
        _index: &DynamicIndex,
        root: Self::Root,
        _returned_widget: &gtk::Widget,
        _sender: FactorySender<Self>,
    ) -> Self::Widgets {
        let widgets = view_output!();
        let receiver = self.thumbnails.request(&self.folder, &self.edit.file, 0);
        let picture = widgets.picture.clone();
        self.waiting = Some(glib::spawn_future_local(async move {
            if let Ok(texture) = receiver.await {
                picture.set_paintable(Some(&texture));
            }
        }));
        widgets
    }

    fn shutdown(&mut self, _widgets: &mut Self::Widgets, _output: relm4::Sender<()>) {
        if let Some(waiting) = self.waiting.take() {
            // Drops the receiver, which withdraws the request.
            waiting.abort();
        }
    }
}
