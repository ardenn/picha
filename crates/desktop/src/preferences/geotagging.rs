//! The tabs about locations and cameras.

use std::path::{Path, PathBuf};

use adw::prelude::*;
use picha_core::config::{self, CameraConfig, Config, ConfigError};
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::{folder_chooser::choose_folder, time_zones};

pub struct Geotagging {
    config: Config,
    zones: gtk::StringList,
    folders_group: adw::PreferencesGroup,
    folder_rows: Vec<adw::ActionRow>,
    /// The second tab.
    cameras_page: adw::PreferencesPage,
    cameras_group: adw::PreferencesGroup,
}

#[derive(Debug)]
pub enum Input {
    ChooseFolder,
    AddFolder(PathBuf),
    RemoveFolder(PathBuf),
    /// In seconds.
    ExactWindow(u32),
    /// In seconds.
    MaxGap(u32),
    /// The time zone at this position in the list was chosen.
    Zone(u32),
    /// The offset of the clock of this camera, in seconds.
    CameraOffset(String, i64),
}

#[relm4::component(pub)]
impl Component for Geotagging {
    type Init = Config;
    type Input = Input;
    /// Why a change couldn't be saved.
    type Output = ConfigError;
    type CommandOutput = ();

    view! {
        // A scrolling page of `PreferencesGroup`s, shown as a tab.
        adw::PreferencesPage {
            set_title: "Geotagging",
            set_icon_name: Some("mark-location-symbolic"),

            // A titled list of rows, drawn as one rounded box.
            #[local_ref]
            add = folders_group -> adw::PreferencesGroup {
                set_title: "Tracks",
                set_description: Some("GPX files in these folders are used for photos from around the same time."),

                #[wrap(Some)]
                set_header_suffix = &gtk::Button {
                    set_valign: gtk::Align::Center,
                    add_css_class: "flat",
                    connect_clicked => Input::ChooseFolder,

                    // An icon and a label side by side, for use inside a button.
                    adw::ButtonContent {
                        set_icon_name: "list-add-symbolic",
                        set_label: "Add Folder…",
                    },
                },
            },

            add = &adw::PreferencesGroup {
                set_title: "Matching",

                // A row with a number, and buttons to change it.
                adw::SpinRow::with_range(0.0, 600.0, 1.0) {
                    set_title: "Exact Match Window",
                    set_subtitle: "Seconds. A track point this close in time counts as exact.",
                    set_value: f64::from(model.config.geotag.exact_window_secs),
                    connect_value_notify[sender] => move |row| {
                        sender.input(Input::ExactWindow(whole(row.value())));
                    },
                },
                adw::SpinRow::with_range(0.0, 1440.0, 1.0) {
                    set_title: "Maximum Interpolation Gap",
                    set_subtitle: "Minutes. Longer gaps leave the photo unmatched, unless you hardly moved.",
                    set_value: f64::from(model.config.geotag.max_interpolation_secs) / 60.0,
                    connect_value_notify[sender] => move |row| {
                        sender.input(Input::MaxGap(whole(row.value()) * 60));
                    },
                },

                // A row that opens a list to choose from.
                #[name = "zone_row"]
                adw::ComboRow {
                    set_title: "Default Time Zone",
                    set_subtitle: "Used if the camera records none and there is no track to tell",
                    set_model: Some(&model.zones),
                    set_selected: time_zones::position(
                        &model.zones,
                        model.config.geotag.default_timezone.as_deref(),
                    ),
                    connect_selected_notify[sender] => move |row| {
                        sender.input(Input::Zone(row.selected()));
                    },
                },
            },
        }
    }

    fn init(
        config: Config,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let mut model = Geotagging {
            config,
            zones: time_zones::names("This Computer’s"),
            folders_group: adw::PreferencesGroup::default(),
            folder_rows: Vec::new(),
            cameras_page: adw::PreferencesPage::default(),
            cameras_group: adw::PreferencesGroup::default(),
        };
        let folders_group = &model.folders_group;
        let widgets = view_output!();
        time_zones::make_searchable(&widgets.zone_row);
        model.show_folders(&sender);
        model.show_cameras(&sender);
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::ChooseFolder => {
                let window = root.root().and_downcast::<gtk::Window>();
                choose_folder(
                    "Choose a Folder with Tracks",
                    window.as_ref(),
                    move |folder| {
                        sender.input(Input::AddFolder(folder));
                    },
                );
            }
            Input::AddFolder(folder) => {
                self.change(&sender, |config| {
                    if !config.geotag.gpx_dirs.contains(&folder) {
                        config.geotag.gpx_dirs.push(folder);
                    }
                });
                self.show_folders(&sender);
            }
            Input::RemoveFolder(folder) => {
                self.change(&sender, |config| {
                    config.geotag.gpx_dirs.retain(|known| *known != folder);
                });
                self.show_folders(&sender);
            }
            Input::ExactWindow(seconds) => {
                self.change(&sender, |config| config.geotag.exact_window_secs = seconds);
            }
            Input::MaxGap(seconds) => {
                self.change(&sender, |config| {
                    config.geotag.max_interpolation_secs = seconds;
                });
            }
            Input::Zone(position) => {
                let name = time_zones::name_at(&self.zones, position);
                self.change(&sender, |config| config.geotag.default_timezone = name);
            }
            Input::CameraOffset(camera, seconds) => {
                self.change(&sender, |config| config.set_clock_offset(&camera, seconds));
            }
        }
    }
}

impl Geotagging {
    /// The tab with the cameras.
    pub fn cameras_page(&self) -> &adw::PreferencesPage {
        &self.cameras_page
    }

    /// Changes the settings and saves them.
    fn change(&mut self, sender: &ComponentSender<Self>, change: impl FnOnce(&mut Config)) {
        let saved = config::default_path().and_then(|path| save(&path, change));
        match saved {
            Ok(config) => self.config = config,
            // Only fails if the dialog has been closed.
            Err(error) => _ = sender.output(error),
        }
    }

    fn show_folders(&mut self, sender: &ComponentSender<Self>) {
        for row in self.folder_rows.drain(..) {
            self.folders_group.remove(&row);
        }
        for folder in &self.config.geotag.gpx_dirs {
            // A list row with a title and subtitle, and room for widgets at either end.
            let row = adw::ActionRow::new();
            // Otherwise an `&` in a name would be read as markup.
            row.set_use_markup(false);
            row.set_title(&folder.display().to_string());
            let button = gtk::Button::with_label("Remove");
            button.set_valign(gtk::Align::Center);
            button.add_css_class("flat");
            let (sender, folder) = (sender.clone(), folder.clone());
            button.connect_clicked(move |_| sender.input(Input::RemoveFolder(folder.clone())));
            row.add_suffix(&button);
            self.folders_group.add(&row);
            self.folder_rows.push(row);
        }
    }

    fn show_cameras(&self, sender: &ComponentSender<Self>) {
        self.cameras_page.set_title("Cameras");
        self.cameras_page
            .set_icon_name(Some("camera-photo-symbolic"));
        self.cameras_page.add(&self.cameras_group);
        self.cameras_group.set_title("Camera Clocks");
        self.cameras_group
            .set_description(Some(if self.config.cameras.is_empty() {
                "None yet. Picha remembers how far off a camera's clock is when you correct it while geotagging."
            } else {
                "How many seconds to add to the time of each camera. Suggested the next time you geotag its photos or \
                 shift their time."
            }));
        for camera in &self.config.cameras {
            self.cameras_group.add(&camera_row(camera, sender));
        }
    }
}

fn camera_row(camera: &CameraConfig, sender: &ComponentSender<Geotagging>) -> adw::SpinRow {
    let limit = f64::from(u32::MAX);
    let row = adw::SpinRow::with_range(-limit, limit, 1.0);
    row.set_use_markup(false);
    row.set_title(&camera.id);
    #[expect(clippy::cast_precision_loss, reason = "far below the limit")]
    row.set_value(camera.clock_offset_secs as f64);
    let (sender, name) = (sender.clone(), camera.id.clone());
    row.connect_value_notify(move |row| {
        #[expect(clippy::cast_possible_truncation, reason = "the row has limits")]
        let seconds = row.value().round() as i64;
        sender.input(Input::CameraOffset(name.clone(), seconds));
    });
    row
}

/// The value of a spin row, which only has whole numbers of 0 or more in this dialog.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the rows have limits"
)]
pub(super) fn whole(value: f64) -> u32 {
    value.round() as u32
}

/// Reads the settings again first, so that nothing changed since is lost. Returns them with the change.
pub(super) fn save(path: &Path, change: impl FnOnce(&mut Config)) -> Result<Config, ConfigError> {
    let mut config = Config::load(path)?;
    change(&mut config);
    config.save(path)?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_keeps_the_other_settings() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("config.toml");
        save(&path, |config| config.set_clock_offset("X100", -37)).unwrap();
        let config = save(&path, |config| config.geotag.exact_window_secs = 5).unwrap();
        assert_eq!(config.clock_offset("X100"), Some(-37));
        assert_eq!(Config::load(&path).unwrap(), config);
    }
}
