//! What a GoPro recorded during the video that is shown: charts and totals below it, a map beside it, and the speed and
//! altitude on top of it.
//!
//! All of them follow the position of the player, and never move by themselves. A click on one of them only asks the
//! player to go there.

use std::{
    fs::File,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use adw::{gio, prelude::*};
use anyhow::Context;
use picha_telemetry::{
    Fix, GpsPoint, Recording,
    export::Format,
    series::Series,
    track::{Totals, totals},
};
use relm4::{Component, ComponentParts, ComponentSender, RelmWidgetExt, adw, gtk};
use tracing::warn;

use super::{
    chart::{Chart, Kind},
    track_map::{Progress, TrackMap},
};
use crate::{folder_chooser::start_folder, toast};

/// What a body at rest feels, in m/s².
const GRAVITY: f64 = 9.806_65;

pub struct Telemetry {
    map: TrackMap,
    /// The speed and altitude, to put on top of the video.
    chips: gtk::Box,
    speed: Chart,
    altitude: Chart,
    force: Chart,
    /// The video that is shown, if any.
    path: Option<PathBuf>,
    progress: Progress,
    /// `None` until it has been read, or if that failed.
    recording: Option<Arc<Recording>>,
    totals: Option<Totals>,
    /// In seconds.
    position: f64,
}

#[derive(Debug)]
pub enum Input {
    /// Show what was recorded during this video, or nothing.
    Open(Option<PathBuf>),
    /// The player is at this position, in seconds.
    Position(f64),
    /// Let the user save the track.
    Export,
    /// Save it in this file.
    ExportTo(PathBuf),
}

#[derive(Debug)]
pub enum Output {
    /// The user wants to see this position, in seconds.
    Seek(f64),
}

#[derive(Debug)]
pub enum CommandOutput {
    Read(PathBuf, Option<Contents>),
    Exported(PathBuf, anyhow::Result<()>),
}

/// What was read from a video, ready to show.
#[derive(Debug)]
pub struct Contents {
    recording: Recording,
    stretches: Vec<Vec<GpsPoint>>,
    force: Series,
}

#[relm4::component(pub)]
impl Component for Telemetry {
    type Init = ();
    type Input = Input;
    type Output = Output;
    type CommandOutput = CommandOutput;

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_spacing: 12,
            set_margin_horizontal: 12,
            set_margin_bottom: 12,

            gtk::Box {
                set_spacing: 12,
                set_homogeneous: true,

                append: &model.speed.widget,
                append: &model.altitude.widget,
                append: &model.force.widget,
            },

            gtk::Box {
                set_homogeneous: true,
                add_css_class: "card",
                add_css_class: "totals",

                #[template]
                Total {
                    #[template_child]
                    title { set_label: "Distance" },
                    #[template_child]
                    value {
                        #[watch]
                        set_label: &model.total(|totals| write_distance(totals.distance)),
                    },
                },
                #[template]
                Total {
                    #[template_child]
                    title { set_label: "Max Speed" },
                    #[template_child]
                    value {
                        #[watch]
                        set_label: &model.total(|totals| write_speed(totals.max_speed * 3.6)),
                    },
                },
                #[template]
                Total {
                    #[template_child]
                    title { set_label: "Elevation Gain" },
                    #[template_child]
                    value {
                        #[watch]
                        set_label: &model.total(|totals| write_metres(totals.climb)),
                    },
                },
                #[template]
                Total {
                    #[template_child]
                    title { set_label: "GPS" },
                    #[template_child]
                    value {
                        #[watch]
                        set_label: &model.gps(),
                    },
                },
            },
        }
    }

    fn init((): (), root: Self::Root, sender: ComponentSender<Self>) -> ComponentParts<Self> {
        let on_seek = || {
            let sender = sender.clone();
            // Only fails if the window has been closed.
            move |position| _ = sender.output(Output::Seek(position))
        };
        let chips = gtk::Box::builder()
            .spacing(8)
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .margin_start(14)
            .margin_top(14)
            // Clicks go to the video below.
            .can_target(false)
            .build();
        for _ in 0..2 {
            let chip = gtk::Label::new(None);
            // Both are in `style.css`.
            chip.add_css_class("chip");
            chip.add_css_class("numeric");
            chips.append(&chip);
        }
        let model = Telemetry {
            map: TrackMap::new(on_seek()),
            chips,
            speed: Chart::new(
                Kind {
                    title: "Speed",
                    colours: ["#b5541f", "#e58a55"],
                    write: write_speed,
                    starts_at_zero: true,
                    least_range: 10.0,
                },
                on_seek(),
            ),
            altitude: Chart::new(
                Kind {
                    title: "Altitude",
                    colours: ["#2f6f73", "#5fb0b5"],
                    write: write_metres,
                    starts_at_zero: false,
                    least_range: 20.0,
                },
                on_seek(),
            ),
            force: Chart::new(
                Kind {
                    title: "G-force",
                    colours: ["#7a5c8a", "#b497c6"],
                    write: |force| format!("{force:.1} g"),
                    starts_at_zero: true,
                    least_range: 2.0,
                },
                on_seek(),
            ),
            path: None,
            progress: Progress::Reading,
            recording: None,
            totals: None,
            position: 0.0,
        };
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::Open(path) if path == self.path => {}
            Input::Open(path) => {
                self.path.clone_from(&path);
                self.show(None, Progress::Reading);
                if let Some(path) = path {
                    sender.spawn_oneshot_command(move || {
                        let contents = read(&path);
                        CommandOutput::Read(path, contents)
                    });
                }
            }
            Input::Position(position) => self.set_position(position),
            Input::Export => self.choose_file(&sender, root),
            Input::ExportTo(file) => {
                if let Some(recording) = self.recording.clone() {
                    sender.spawn_oneshot_command(move || {
                        let result = export(&recording, &file);
                        CommandOutput::Exported(file, result)
                    });
                }
            }
        }
    }

    fn update_cmd(
        &mut self,
        output: CommandOutput,
        _sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        match output {
            // Another video may have been opened since.
            CommandOutput::Read(path, contents) if self.path.as_ref() == Some(&path) => {
                let progress = match contents {
                    Some(_) => Progress::Read,
                    None => Progress::Failed,
                };
                self.show(contents, progress);
            }
            CommandOutput::Read(..) => {}
            CommandOutput::Exported(file, Ok(())) => {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                toast::show(format!("Saved {name}"));
            }
            CommandOutput::Exported(_, Err(error)) => toast::show_error(error),
        }
    }
}

/// A name with a value below it.
#[relm4::widget_template(pub)]
impl relm4::WidgetTemplate for Total {
    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,

            #[name = "title"]
            gtk::Label {
                set_xalign: 0.0,
                add_css_class: "caption",
                add_css_class: "dim-label",
            },
            #[name = "value"]
            gtk::Label {
                set_xalign: 0.0,
                set_ellipsize: gtk::pango::EllipsizeMode::End,
                add_css_class: "title-4",
                add_css_class: "numeric",
            },
        }
    }
}

impl Telemetry {
    /// The map, for beside the video.
    pub fn map(&self) -> &gtk::Overlay {
        &self.map.widget
    }

    /// The speed and altitude, for on top of the video.
    pub fn chips(&self) -> &gtk::Box {
        &self.chips
    }

    #[cfg(test)]
    pub fn is_read(&self) -> bool {
        self.recording.is_some()
    }

    /// Where the player is, in seconds.
    pub fn position(&self) -> f64 {
        self.position
    }

    fn show(&mut self, contents: Option<Contents>, progress: Progress) {
        self.progress = progress;
        let (recording, stretches, force) = match contents {
            Some(contents) => (Some(contents.recording), contents.stretches, contents.force),
            None => (None, Vec::new(), Series::default()),
        };
        let duration = recording
            .as_ref()
            .map_or(0.0, |recording| recording.duration.as_secs_f64());
        let series = |value: fn(&GpsPoint) -> f64| {
            let piece = |stretch: &Vec<GpsPoint>| {
                let points = stretch.iter();
                points
                    .map(|point| (point.video_time.as_secs_f64(), value(point)))
                    .collect()
            };
            Series::new(stretches.iter().map(piece).collect())
        };
        self.speed.show(series(|point| point.speed * 3.6), duration);
        self.altitude.show(series(|point| point.altitude), duration);
        self.force.show(force, duration);
        self.totals = totals(&stretches);
        self.map.show(&stretches, progress);
        self.recording = recording.map(Arc::new);
        self.set_position(self.position);
    }

    fn set_position(&mut self, position: f64) {
        self.position = position;
        for chart in [&self.speed, &self.altitude, &self.force] {
            chart.set_position(position);
        }
        self.map.set_position(position);
        let mut chip = self.chips.first_child();
        for text in [self.speed.text(), self.altitude.text()] {
            let label = chip.and_downcast::<gtk::Label>();
            if let Some(label) = &label {
                label.set_label(&text);
                // It has no value while the GPS is lost.
                label.set_visible(text != "–");
            }
            chip = label.and_then(|label| label.next_sibling());
        }
    }

    fn total(&self, write: impl Fn(&Totals) -> String) -> String {
        self.totals.as_ref().map_or_else(|| "–".to_owned(), write)
    }

    /// How sure the camera was of where it was at the playhead.
    fn gps(&self) -> String {
        let Some(recording) = &self.recording else {
            let text = match self.progress {
                Progress::Reading => "Reading…",
                Progress::Read | Progress::Failed => "–",
            };
            return text.to_owned();
        };
        let points = &recording.gps;
        let after = points.partition_point(|point| point.video_time.as_secs_f64() < self.position);
        match points.get(after).or(points.last()) {
            None => "None".to_owned(),
            Some(point) => match point.fix {
                Fix::None => "No fix".to_owned(),
                Fix::TwoD => format!("2D fix · DOP {:.1}", point.dilution),
                Fix::ThreeD => format!("3D fix · DOP {:.1}", point.dilution),
            },
        }
    }

    fn choose_file(&self, sender: &ComponentSender<Self>, root: &gtk::Box) {
        let (Some(path), Some(recording)) = (&self.path, &self.recording) else {
            return;
        };
        if recording.gps.is_empty() {
            toast::show("This video has no GPS to export");
            return;
        }
        let name = path.with_extension("gpx");
        let name = name.file_name().unwrap_or_default().to_string_lossy();
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("GPX, CSV or GeoJSON"));
        for extension in ["gpx", "csv", "geojson"] {
            filter.add_suffix(extension);
        }
        // Asks before it replaces a file.
        let dialog = gtk::FileDialog::builder()
            .title("Export Track")
            .initial_folder(&start_folder(None))
            .initial_name(&*name)
            .default_filter(&filter)
            .build();
        let window = root.root().and_downcast::<gtk::Window>();
        let sender = sender.clone();
        dialog.save(
            window.as_ref(),
            gio::Cancellable::NONE,
            move |file| match file.map(|file| file.path()) {
                Ok(Some(path)) => sender.input(Input::ExportTo(path)),
                Ok(None) => toast::show("Choose a folder on this computer"),
                // Closing the dialog counts as an error too.
                Err(error) => warn!("did not choose a file: {error}"),
            },
        );
    }
}

/// Reads the telemetry of a video. The log says why if that fails.
fn read(path: &Path) -> Option<Contents> {
    let recording = Recording::open(path)
        .inspect_err(|error| {
            warn!(
                "could not read the telemetry of {}: {error}",
                path.display()
            );
        })
        .ok()?;
    let force = recording.acceleration.iter();
    let force = force
        .map(|reading| {
            (
                reading.video_time.as_secs_f64(),
                reading.magnitude() / GRAVITY,
            )
        })
        .collect();
    Some(Contents {
        stretches: recording.stretches(),
        force: Series::new(vec![force]),
        recording,
    })
}

fn export(recording: &Recording, file: &Path) -> anyhow::Result<()> {
    let format =
        Format::from_path(file).context("the name has to end in .gpx, .csv or .geojson")?;
    if format != Format::Csv && recording.stretches().is_empty() {
        anyhow::bail!("the camera never knew where it was, so there is no track to export");
    }
    let mut writer = BufWriter::new(
        File::create(file).with_context(|| format!("could not create {}", file.display()))?,
    );
    format
        .write(recording, &mut writer)
        .and_then(|()| writer.flush())
        .with_context(|| format!("could not write {}", file.display()))
}

/// Writes a speed in km/h.
fn write_speed(speed: f64) -> String {
    format!("{speed:.1} km/h")
}

fn write_distance(metres: f64) -> String {
    if metres < 1000.0 {
        write_metres(metres)
    } else {
        format!("{:.1} km", metres / 1000.0)
    }
}

/// Writes metres as in "1,846 m".
fn write_metres(metres: f64) -> String {
    let digits = format!("{:.0}", metres.abs());
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    let sign = if metres <= -0.5 { "−" } else { "" };
    format!("{sign}{text} m")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_values() {
        assert_eq!(write_metres(1846.4), "1,846 m");
        assert_eq!(write_metres(1_234_567.0), "1,234,567 m");
        assert_eq!(write_metres(-12.0), "−12 m");
        assert_eq!(write_metres(-0.2), "0 m");
        assert_eq!(write_distance(940.0), "940 m");
        assert_eq!(write_distance(18_420.0), "18.4 km");
    }

    #[test]
    fn exports_only_to_a_known_kind_of_file() {
        let folder = tempfile::tempdir().unwrap();
        let recording = Recording::default();
        let video = folder.path().join("GX010001.MP4");
        export(&recording, &video).unwrap_err();
        export(&recording, &folder.path().join("ride.gpx")).unwrap_err();
        assert_eq!(folder.path().read_dir().unwrap().count(), 0);
        export(&recording, &folder.path().join("ride.csv")).unwrap();
    }
}
