//! The dialog to make a video from another: faster, with its telemetry on top, or both.

use std::{path::PathBuf, sync::Arc, time::Duration};

use adw::{gdk, prelude::*};
use picha_core::{
    database::Database,
    make_video::{self, Colour, Colours, MakeError, Order, Preview},
    scan::MediaFile,
};
use relm4::{Component, ComponentParts, ComponentSender, RelmWidgetExt, adw, gtk};
use tracing::warn;

use crate::{details::to_texture, progress, report::took};

/// The longest side of the preview, in pixels. Enough for a sharp one on a screen with twice as many pixels.
const PREVIEW_SIDE: u32 = 1280;
/// How many times as fast a video can be made, with the names of the buttons.
const SPEEDS: [(u32, &str); 5] = [
    (1, "Normal"),
    (4, "4×"),
    (8, "8×"),
    (15, "15×"),
    (30, "30×"),
];
const DEFAULT_SPEED: u32 = 8;

pub struct MakeVideo {
    video: MediaFile,
    speed: u32,
    /// Whether to show the telemetry, if there is any.
    wants_telemetry: bool,
    colours: Colours,
    /// Videos that were made from this one before, which the new one can replace.
    earlier: Vec<PathBuf>,
    replaces_earlier: bool,
    /// `None` until it has been read.
    preview: Option<Arc<Preview>>,
    picture: Option<gdk::Texture>,
    /// Why there is no preview, and so nothing to make either.
    error: Option<String>,
}

pub struct Init {
    pub video: MediaFile,
    /// `None` if it isn't known.
    pub import_folder: Option<PathBuf>,
    /// Which frame to show, in seconds.
    pub position: f64,
}

#[derive(Debug)]
pub enum Input {
    Speed(u32),
    Telemetry(bool),
    LineColour(Colour),
    DotColour(Colour),
    ReplaceEarlier(bool),
    Make,
    Cancel,
}

#[derive(Debug)]
pub enum CommandOutput {
    Read(Result<Preview, MakeError>),
    /// The preview for this look.
    Drawn(Look, Result<Option<gdk::Texture>, MakeError>),
    /// The videos that were made from this one before.
    Earlier(anyhow::Result<Vec<PathBuf>>),
}

/// What the preview depends on: the speed, and the colours of the telemetry if it is shown.
type Look = (u32, Option<Colours>);

#[relm4::component(pub)]
impl Component for MakeVideo {
    type Init = Init;
    type Input = Input;
    type Output = Order;
    type CommandOutput = CommandOutput;

    view! {
        // Shown inside the window, over the rest of it.
        adw::Dialog {
            set_title: "Make Video",
            // Grows when more rows are shown.
            set_follows_content_size: true,

            // Keeps bars fixed at the top or bottom, with the content between them.
            #[wrap(Some)]
            set_child = &adw::ToolbarView {
                add_top_bar = &adw::HeaderBar {
                    // The buttons at either end take their place.
                    set_show_start_title_buttons: false,
                    set_show_end_title_buttons: false,

                    pack_start = &gtk::Button {
                        set_label: "Cancel",
                        connect_clicked => Input::Cancel,
                    },
                    pack_end = &gtk::Button {
                        set_label: "Make",
                        add_css_class: "suggested-action",
                        #[watch]
                        set_sensitive: model.can_make(),
                        connect_clicked => Input::Make,
                    },
                },

                // Adds a scroll bar when its content is too high for the window.
                gtk::ScrolledWindow {
                    set_hscrollbar_policy: gtk::PolicyType::Never,
                    set_propagate_natural_height: true,

                    gtk::Box {
                        set_orientation: gtk::Orientation::Vertical,
                        set_spacing: 18,
                        set_width_request: 640,
                        set_margin_start: 20,
                        set_margin_end: 20,
                        set_margin_bottom: 20,

                        // Gives its child no more than this width, which leaves room for all rows in a small window.
                        adw::Clamp {
                            set_maximum_size: 460,

                            // Draws widgets on top of its child, which decides the size.
                            gtk::Overlay {
                                set_overflow: gtk::Overflow::Hidden,
                                // In `style.css`.
                                add_css_class: "stage",

                                #[wrap(Some)]
                                set_child = &gtk::Picture {
                                    set_height_request: 245,
                                    #[watch]
                                    set_paintable: model.picture.as_ref(),
                                },

                                // Turns for as long as it is there.
                                add_overlay = &adw::Spinner {
                                    set_halign: gtk::Align::Center,
                                    set_valign: gtk::Align::Center,
                                    set_size_request: (32, 32),
                                    #[watch]
                                    set_visible: model.picture.is_none() && model.error.is_none(),
                                },

                                add_overlay = &gtk::Label {
                                    set_wrap: true,
                                    set_margin_all: 24,
                                    #[watch]
                                    set_visible: model.error.is_some(),
                                    #[watch]
                                    set_label: model.error.as_deref().unwrap_or_default(),
                                },
                            },
                        },

                        // A titled list of rows, drawn as one rounded box.
                        adw::PreferencesGroup {
                            set_description: Some(
                                "The original stays as it is. The new video isn’t uploaded until you include it."
                            ),

                            // A list row with a title and subtitle, and room for widgets at either end.
                            adw::ActionRow {
                                set_title: "Speed",
                                #[watch]
                                set_subtitle: &model.length(),

                                // A row of buttons of which one is always chosen.
                                #[name = "speeds"]
                                add_suffix = &adw::ToggleGroup {
                                    add_css_class: "filters",
                                    set_valign: gtk::Align::Center,
                                },
                            },

                            // A row with a switch.
                            adw::SwitchRow {
                                set_title: "Telemetry",
                                set_subtitle: "Speed, altitude, distance and route",
                                #[watch]
                                set_visible: model.has_track(),
                                connect_active_notify[sender] => move |row| {
                                    sender.input(Input::Telemetry(row.is_active()));
                                },
                            },

                            adw::ActionRow {
                                set_title: "Route and Speed",
                                #[watch]
                                set_visible: model.telemetry().is_some(),

                                // Shows a colour, and opens a dialog to choose another.
                                add_suffix = &gtk::ColorDialogButton {
                                    set_valign: gtk::Align::Center,
                                    set_dialog: &colour_dialog("Colour of the Route and Speed"),
                                    set_rgba: &to_rgba(model.colours.line),
                                    connect_rgba_notify[sender] => move |button| {
                                        sender.input(Input::LineColour(from_rgba(&button.rgba())));
                                    },
                                },
                            },

                            adw::ActionRow {
                                set_title: "Position",
                                #[watch]
                                set_visible: model.telemetry().is_some(),

                                add_suffix = &gtk::ColorDialogButton {
                                    set_valign: gtk::Align::Center,
                                    set_dialog: &colour_dialog("Colour of the Position"),
                                    set_rgba: &to_rgba(model.colours.dot),
                                    connect_rgba_notify[sender] => move |button| {
                                        sender.input(Input::DotColour(from_rgba(&button.rgba())));
                                    },
                                },
                            },

                            adw::SwitchRow {
                                #[watch]
                                set_title: &replace_title(&model.earlier),
                                // Otherwise an `&` in a name would be read as markup.
                                set_use_markup: false,
                                set_subtitle: "Goes to the trash once the new video is ready",
                                #[watch]
                                set_visible: !model.earlier.is_empty(),
                                set_active: model.replaces_earlier,
                                connect_active_notify[sender] => move |row| {
                                    sender.input(Input::ReplaceEarlier(row.is_active()));
                                },
                            },
                        },
                    },
                },
            },
        }
    }

    fn init(
        Init {
            video,
            import_folder,
            position,
        }: Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = MakeVideo {
            video: video.clone(),
            speed: DEFAULT_SPEED,
            wants_telemetry: false,
            colours: Colours::default(),
            earlier: Vec::new(),
            replaces_earlier: true,
            preview: None,
            picture: None,
            error: None,
        };
        if let Some(folder) = import_folder {
            let video = video.clone();
            sender.spawn_oneshot_command(move || {
                let find = || {
                    let database = Database::open_default()?;
                    Ok(make_video::earlier(&database, &folder, &video)?)
                };
                CommandOutput::Earlier(find())
            });
        }
        sender.spawn_oneshot_command(move || {
            let position = Duration::try_from_secs_f64(position).unwrap_or_default();
            CommandOutput::Read(Preview::open(&video.path, position, PREVIEW_SIDE))
        });
        let widgets = view_output!();
        for (speed, label) in SPEEDS {
            let toggle = adw::Toggle::builder()
                .name(speed.to_string())
                .label(label)
                .build();
            widgets.speeds.add(toggle);
        }
        widgets
            .speeds
            .set_active_name(Some(&DEFAULT_SPEED.to_string()));
        widgets.speeds.connect_active_name_notify(move |group| {
            let speed = group.active_name().and_then(|name| name.parse().ok());
            if let Some(speed) = speed {
                sender.input(Input::Speed(speed));
            }
        });
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::LineColour(line) => {
                self.colours.line = line;
                self.draw(&sender);
            }
            Input::DotColour(dot) => {
                self.colours.dot = dot;
                self.draw(&sender);
            }
            Input::Speed(speed) => {
                self.speed = speed;
                self.draw(&sender);
            }
            Input::Telemetry(wants_telemetry) => {
                self.wants_telemetry = wants_telemetry;
                self.draw(&sender);
            }
            Input::ReplaceEarlier(replaces_earlier) => self.replaces_earlier = replaces_earlier,
            Input::Make => {
                // Only fails if the window has been closed.
                let _ = sender.output(Order {
                    original: self.video.clone(),
                    speed: self.speed,
                    telemetry: self.telemetry(),
                    // Those that weren't found, or not yet, weren't shown to the user either.
                    replaces_earlier: self.replaces_earlier && !self.earlier.is_empty(),
                });
                root.close();
            }
            Input::Cancel => _ = root.close(),
        }
    }

    fn update_cmd(
        &mut self,
        output: CommandOutput,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        match output {
            CommandOutput::Read(Ok(preview)) => {
                self.preview = Some(Arc::new(preview));
                self.draw(&sender);
            }
            CommandOutput::Earlier(Ok(earlier)) => self.earlier = earlier,
            CommandOutput::Earlier(Err(error)) => {
                warn!("could not look for earlier videos: {error:#}");
            }
            CommandOutput::Drawn(look, Ok(picture)) => {
                // Something else may have been chosen since.
                if look == self.look() {
                    self.picture = picture;
                }
            }
            CommandOutput::Read(Err(error)) | CommandOutput::Drawn(_, Err(error)) => {
                let error = format!("{:#}", anyhow::Error::from(error));
                warn!("no preview of {}: {error}", self.video.path.display());
                self.error = Some(crate::progress::capitalised(&error));
            }
        }
    }
}

impl MakeVideo {
    fn has_track(&self) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|preview| preview.has_track())
    }

    /// The colours of the telemetry, if it is to be shown.
    fn telemetry(&self) -> Option<Colours> {
        (self.wants_telemetry && self.has_track()).then_some(self.colours)
    }

    fn look(&self) -> Look {
        (self.speed, self.telemetry())
    }

    /// Whether the new video would differ from the original.
    fn can_make(&self) -> bool {
        self.preview.is_some() && (self.speed > 1 || self.telemetry().is_some())
    }

    /// What to say about how long the new video is.
    fn length(&self) -> String {
        self.preview
            .as_ref()
            .map_or_else(String::new, |preview| lengths(preview.length(), self.speed))
    }

    /// Draws the preview as it is chosen now.
    fn draw(&self, sender: &ComponentSender<Self>) {
        let Some(preview) = self.preview.clone() else {
            return;
        };
        let (speed, telemetry) = self.look();
        sender.spawn_oneshot_command(move || {
            let picture = preview.draw(speed, telemetry).map(to_texture);
            CommandOutput::Drawn((speed, telemetry), picture)
        });
    }
}

/// Such as `1 min 50 s becomes 13 s`.
fn lengths(original: Duration, speed: u32) -> String {
    let length = took(original);
    if speed == 1 {
        format!("Stays {length}")
    } else {
        format!("{length} becomes {}", took(original / speed))
    }
}

/// Such as `Replace GX010138_8x.mp4`.
fn replace_title(earlier: &[PathBuf]) -> String {
    match earlier {
        [video] => format!("Replace {}", progress::name(video)),
        _ => format!("Replace {} Earlier Videos", earlier.len()),
    }
}

fn colour_dialog(title: &str) -> gtk::ColorDialog {
    gtk::ColorDialog::builder()
        .title(title)
        .with_alpha(false)
        .build()
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "the screen shows far fewer"
)]
fn to_rgba(Colour(red, green, blue): Colour) -> gdk::RGBA {
    gdk::RGBA::new(red as f32, green as f32, blue as f32, 1.0)
}

fn from_rgba(colour: &gdk::RGBA) -> Colour {
    Colour(
        colour.red().into(),
        colour.green().into(),
        colour.blue().into(),
    )
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use adw::glib;
    use picha_core::media::MediaKind;
    use relm4::ComponentController;

    use super::*;

    /// Saves a picture of the dialog if `PICHA_TEST_PICTURE` has a path for it.
    #[test]
    #[ignore = "needs a desktop, and the path of a GoPro video with GPS in `PICHA_TEST_VIDEO`"]
    fn shows_a_preview_that_follows_the_colours() {
        let path = PathBuf::from(std::env::var_os("PICHA_TEST_VIDEO").unwrap());
        let metadata = path.metadata().unwrap();
        let video = MediaFile {
            path,
            kind: MediaKind::Video,
            size: metadata.len(),
            modified: metadata.modified().unwrap(),
        };
        adw::init().unwrap();
        relm4::set_global_css(include_str!("../style.css"));
        let window = adw::Window::builder()
            .default_width(1100)
            .default_height(860)
            .build();
        window.present();
        let position = 5.0;
        let dialog = MakeVideo::builder()
            .launch(Init {
                video,
                import_folder: None,
                position,
            })
            .detach();
        dialog.widget().present(Some(&window));
        let wait_for = |what: &str, holds: &dyn Fn(&MakeVideo) -> bool| {
            let start = Instant::now();
            while !holds(&dialog.model()) {
                glib::MainContext::default().iteration(false);
                assert!(start.elapsed().as_secs() < 15, "{what}");
            }
        };
        wait_for("shows the preview", &|model| model.picture.is_some());
        let plain = dialog.model().picture.clone();
        dialog.emit(Input::Telemetry(true));
        wait_for("adds the telemetry", &|model| model.picture != plain);
        let first = dialog.model().picture.clone();
        dialog.emit(Input::LineColour(Colour(1.0, 0.0, 0.0)));
        wait_for("draws it again", &|model| model.picture != first);

        if let Some(path) = std::env::var_os("PICHA_TEST_PICTURE") {
            let start = Instant::now();
            // Until the dialog has slid in.
            while start.elapsed().as_secs() < 2 {
                glib::MainContext::default().iteration(false);
            }
            let snapshot = gtk::Snapshot::new();
            let (width, height) = (window.width(), window.height());
            let paintable = gtk::WidgetPaintable::new(Some(&window));
            paintable.snapshot(&snapshot, width.into(), height.into());
            let picture = window
                .renderer()
                .unwrap()
                .render_texture(snapshot.to_node().unwrap(), None);
            picture.save_to_png(path).unwrap();
        }
    }

    #[test]
    fn says_how_long_the_new_video_is() {
        let original = Duration::from_millis(110_644);
        assert_eq!(lengths(original, 8), "1 min 50 s becomes 13 s");
        assert_eq!(lengths(original, 1), "Stays 1 min 50 s");
    }

    #[test]
    fn names_the_video_it_replaces() {
        let videos = ["/photos/a_8x.mp4", "/photos/a_15x.mp4"].map(PathBuf::from);
        assert_eq!(replace_title(&videos[..1]), "Replace a_8x.mp4");
        assert_eq!(replace_title(&videos), "Replace 2 Earlier Videos");
    }

    #[test]
    fn colours_survive_the_button() {
        let Colours { line, .. } = Colours::default();
        let Colour(red, green, blue) = from_rgba(&to_rgba(line));
        for (after, before) in [(red, line.0), (green, line.1), (blue, line.2)] {
            assert!((after - before).abs() < 1e-6);
        }
    }
}
