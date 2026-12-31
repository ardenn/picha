//! The dialog to save a copy of a video with its telemetry on top.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use adw::{gdk, gio, glib, prelude::*};
use picha_core::make_video::{Colour, Colours, MakeError, NewVideo, Preview};
use relm4::{Component, ComponentParts, ComponentSender, RelmWidgetExt, adw, gtk};
use tracing::warn;

use crate::{details::to_texture, toast};

/// The longest side of the preview, in pixels. Enough for a sharp one on a screen with twice as many pixels.
const PREVIEW_SIDE: u32 = 1280;

pub struct ExportVideo {
    video: PathBuf,
    colours: Colours,
    /// `None` until it has been read.
    preview: Option<Arc<Preview>>,
    picture: Option<gdk::Texture>,
    /// Why there is no preview, and so nothing to export either.
    error: Option<String>,
}

pub struct Init {
    pub video: PathBuf,
    /// Which frame to show, in seconds.
    pub position: f64,
}

#[derive(Debug)]
pub enum Input {
    LineColour(Colour),
    DotColour(Colour),
    /// Let the user choose a file.
    Choose,
    Chosen(PathBuf),
    Cancel,
}

#[derive(Debug)]
pub enum CommandOutput {
    Read(Result<Preview, MakeError>),
    /// The preview with these colours.
    Drawn(Colours, Result<Option<gdk::Texture>, MakeError>),
}

#[relm4::component(pub)]
impl Component for ExportVideo {
    type Init = Init;
    type Input = Input;
    type Output = NewVideo;
    type CommandOutput = CommandOutput;

    view! {
        // Shown inside the window, over the rest of it.
        adw::Dialog {
            set_title: "Export Video with Telemetry",
            set_content_width: 720,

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
                        set_label: "Export…",
                        add_css_class: "suggested-action",
                        #[watch]
                        set_sensitive: model.preview.is_some(),
                        connect_clicked => Input::Choose,
                    },
                },

                gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,
                    set_spacing: 18,
                    set_margin_start: 20,
                    set_margin_end: 20,
                    set_margin_bottom: 20,

                    // Draws widgets on top of its child, which decides the size.
                    gtk::Overlay {
                        set_overflow: gtk::Overflow::Hidden,
                        // In `style.css`.
                        add_css_class: "stage",

                        #[wrap(Some)]
                        set_child = &gtk::Picture {
                            // As high as a video of 16 by 9 is at this width.
                            set_height_request: 369,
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

                    // A titled list of rows, drawn as one rounded box.
                    adw::PreferencesGroup {
                        set_description: Some(
                            "The video stays as it is. The new one has the same size and sound, and isn’t uploaded."
                        ),

                        // A list row with a title and subtitle, and room for widgets at either end.
                        adw::ActionRow {
                            set_title: "Route and Speed",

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

                            add_suffix = &gtk::ColorDialogButton {
                                set_valign: gtk::Align::Center,
                                set_dialog: &colour_dialog("Colour of the Position"),
                                set_rgba: &to_rgba(model.colours.dot),
                                connect_rgba_notify[sender] => move |button| {
                                    sender.input(Input::DotColour(from_rgba(&button.rgba())));
                                },
                            },
                        },
                    },
                },
            },
        }
    }

    fn init(
        Init { video, position }: Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = ExportVideo {
            video: video.clone(),
            colours: Colours::default(),
            preview: None,
            picture: None,
            error: None,
        };
        sender.spawn_oneshot_command(move || {
            let position = Duration::try_from_secs_f64(position).unwrap_or_default();
            CommandOutput::Read(Preview::open(&video, position, PREVIEW_SIDE))
        });
        let widgets = view_output!();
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
            Input::Choose => choose_file(&self.video, &sender, root),
            Input::Chosen(copy) => {
                // Only fails if the window has been closed.
                let _ = sender.output(NewVideo {
                    video: self.video.clone(),
                    copy,
                    // The dialog for the file has asked.
                    replace: true,
                    speed: 1,
                    telemetry: Some(self.colours),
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
            CommandOutput::Drawn(colours, Ok(picture)) => {
                // Another colour may have been chosen since.
                if colours == self.colours {
                    self.picture = picture;
                }
            }
            CommandOutput::Read(Err(error)) | CommandOutput::Drawn(_, Err(error)) => {
                let error = format!("{:#}", anyhow::Error::from(error));
                warn!("no preview of {}: {error}", self.video.display());
                self.error = Some(crate::progress::capitalised(&error));
            }
        }
    }
}

impl ExportVideo {
    /// Draws the preview with the colours that are chosen now.
    fn draw(&self, sender: &ComponentSender<Self>) {
        let Some(preview) = self.preview.clone() else {
            return;
        };
        let colours = self.colours;
        sender.spawn_oneshot_command(move || {
            CommandOutput::Drawn(colours, preview.draw(colours).map(to_texture))
        });
    }
}

/// Asks where to save the copy, and before replacing a file.
fn choose_file(video: &Path, sender: &ComponentSender<ExportVideo>, root: &adw::Dialog) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("MP4"));
    filter.add_suffix("mp4");
    let folder = glib::user_special_dir(glib::UserDirectory::Videos);
    let dialog = gtk::FileDialog::builder()
        .title("Export Video")
        .initial_name(copy_name(video))
        .default_filter(&filter)
        .build();
    dialog.set_initial_folder(folder.map(gio::File::for_path).as_ref());
    let window = root.root().and_downcast::<gtk::Window>();
    let sender = sender.clone();
    dialog.save(
        window.as_ref(),
        gio::Cancellable::NONE,
        move |file| match file.map(|file| file.path()) {
            Ok(Some(path)) => sender.input(Input::Chosen(path)),
            Ok(None) => toast::show("Choose a folder on this computer"),
            // Closing the dialog counts as an error too.
            Err(error) => warn!("did not choose a file: {error}"),
        },
    );
}

/// Such as `GX010155 with telemetry.mp4`.
fn copy_name(video: &Path) -> String {
    let name = video.file_stem().unwrap_or_default().to_string_lossy();
    format!("{name} with telemetry.mp4")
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

    use relm4::ComponentController;

    use super::*;

    /// Saves a picture of the dialog if `PICHA_TEST_PICTURE` has a path for it.
    #[test]
    #[ignore = "needs a desktop, and the path of a GoPro video with GPS in `PICHA_TEST_VIDEO`"]
    fn shows_a_preview_that_follows_the_colours() {
        let video = PathBuf::from(std::env::var_os("PICHA_TEST_VIDEO").unwrap());
        adw::init().unwrap();
        relm4::set_global_css(include_str!("../style.css"));
        let window = adw::Window::builder()
            .default_width(1100)
            .default_height(860)
            .build();
        window.present();
        let position = 5.0;
        let dialog = ExportVideo::builder()
            .launch(Init { video, position })
            .detach();
        dialog.widget().present(Some(&window));
        let wait_for = |what: &str, holds: &dyn Fn(&ExportVideo) -> bool| {
            let start = Instant::now();
            while !holds(&dialog.model()) {
                glib::MainContext::default().iteration(false);
                assert!(start.elapsed().as_secs() < 15, "{what}");
            }
        };
        wait_for("shows the preview", &|model| model.picture.is_some());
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
    fn suggests_a_name_that_is_not_that_of_the_video() {
        let name = copy_name(Path::new("/videos/GX010155.MP4"));
        assert_eq!(name, "GX010155 with telemetry.mp4");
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
