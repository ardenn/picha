//! The rows about single files in the details of a job.

use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use adw::prelude::*;
use picha_core::{media::MediaKind, transfer::ActiveUpload};
use relm4::{
    FactorySender, adw, gtk,
    prelude::{DynamicIndex, FactoryComponent},
};

use crate::progress::{Failure, Waiting, name};

/// A file that is being sent.
pub struct SendingRow {
    pub upload: ActiveUpload,
}

#[relm4::factory(pub)]
impl FactoryComponent for SendingRow {
    type Init = ActiveUpload;
    type Input = ();
    type Output = ();
    type CommandOutput = ();
    type ParentWidget = adw::PreferencesGroup;

    view! {
        // A list row with a title and subtitle, and room for widgets at either end.
        adw::ActionRow {
            // Otherwise an `&` in a name would be read as markup.
            set_use_markup: false,
            set_title: &name(&self.upload.path),
            set_title_lines: 1,
            set_subtitle: &gtk::glib::format_size(self.upload.size),

            add_prefix = &gtk::Image {
                set_icon_name: Some(file_icon(&self.upload.path)),
            },

            add_suffix = &gtk::ProgressBar {
                set_width_request: 130,
                set_valign: gtk::Align::Center,
                #[watch]
                set_fraction: self.upload.fraction(),
            },
            add_suffix = &gtk::Label {
                // Wide enough for "100%", so that the bar doesn't move.
                set_width_chars: 5,
                set_xalign: 1.0,
                add_css_class: "caption",
                add_css_class: "dim-label",
                add_css_class: "numeric",
                #[watch]
                set_label: &format!("{:.0}%", (self.upload.fraction() * 100.0).floor()),
            },
        }
    }

    fn init_model(
        upload: ActiveUpload,
        _index: &DynamicIndex,
        _sender: FactorySender<Self>,
    ) -> Self {
        Self { upload }
    }
}

/// Upload this file now, or once more.
#[derive(Debug)]
pub struct Retry(pub PathBuf);

/// A file that waits for another attempt.
pub struct WaitingRow {
    pub waiting: Waiting,
    /// How many seconds are left.
    pub seconds: u64,
    /// Whether the upload is paused, so that there is no new attempt until that ends.
    pub is_paused: bool,
}

impl WaitingRow {
    pub fn seconds_left(waiting: &Waiting) -> u64 {
        let left = waiting.until.saturating_duration_since(Instant::now());
        // Rounded up, so that it doesn't say 0 while there is still a moment to go.
        left.as_millis().div_ceil(1000).try_into().unwrap_or(0)
    }

    fn subtitle(&self) -> String {
        let reason = &self.waiting.reason;
        match self.seconds {
            _ if self.is_paused => format!("{reason} · trying again after the pause"),
            0 => format!("{reason} · trying again soon"),
            seconds => format!("{reason} · trying again in {seconds} s"),
        }
    }
}

#[relm4::factory(pub)]
impl FactoryComponent for WaitingRow {
    /// The file, and whether the upload is paused.
    type Init = (Waiting, bool);
    type Input = ();
    type Output = Retry;
    type CommandOutput = ();
    type ParentWidget = adw::PreferencesGroup;

    view! {
        adw::ActionRow {
            set_use_markup: false,
            set_title: &name(&self.waiting.path),
            #[watch]
            set_subtitle: &self.subtitle(),

            add_prefix = &gtk::Image {
                set_icon_name: Some("document-open-recent-symbolic"),
                add_css_class: "warning",
            },

            add_suffix = &gtk::Button {
                set_label: "Retry Now",
                set_valign: gtk::Align::Center,
                #[watch]
                set_sensitive: !self.is_paused,
                connect_clicked[sender, path = self.waiting.path.clone()] => move |_| {
                    // Only fails if the window has been closed.
                    let _ = sender.output(Retry(path.clone()));
                },
            },
        }
    }

    fn init_model(
        (waiting, is_paused): Self::Init,
        _index: &DynamicIndex,
        _sender: FactorySender<Self>,
    ) -> Self {
        let seconds = Self::seconds_left(&waiting);
        Self {
            waiting,
            seconds,
            is_paused,
        }
    }
}

/// Which files that failed can be tried again now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retries {
    None,
    /// The job is still running, so only those that can join it again.
    Rejoining,
    All,
}

/// A file that failed, and why.
pub struct FailureRow {
    pub failure: Failure,
    retries: Retries,
}

impl FailureRow {
    fn can_retry(&self) -> bool {
        match self.retries {
            Retries::None => false,
            Retries::Rejoining => self.failure.can_rejoin,
            Retries::All => true,
        }
    }
}

#[relm4::factory(pub)]
impl FactoryComponent for FailureRow {
    type Init = (Failure, Retries);
    type Input = Retries;
    type Output = Retry;
    type CommandOutput = ();
    type ParentWidget = adw::PreferencesGroup;

    view! {
        adw::ActionRow {
            set_use_markup: false,
            set_title: &self.failure.name,
            set_subtitle: &self.failure.reason,
            set_subtitle_selectable: true,

            add_prefix = &gtk::Image {
                set_icon_name: Some("dialog-warning-symbolic"),
                add_css_class: "error",
            },

            add_suffix = &gtk::Button {
                set_label: "Retry",
                set_valign: gtk::Align::Center,
                set_visible: self.failure.path.is_some(),
                #[watch]
                set_sensitive: self.can_retry(),
                connect_clicked[sender, path = self.failure.path.clone()] => move |_| {
                    if let Some(path) = path.clone() {
                        let _ = sender.output(Retry(path));
                    }
                },
            },
        }
    }

    fn init_model(
        (failure, retries): Self::Init,
        _index: &DynamicIndex,
        _sender: FactorySender<Self>,
    ) -> Self {
        Self { failure, retries }
    }

    fn update(&mut self, retries: Retries, _sender: FactorySender<Self>) {
        self.retries = retries;
    }
}

pub fn file_icon(path: &Path) -> &'static str {
    match MediaKind::from_path(path) {
        Some(MediaKind::Video) => "video-x-generic-symbolic",
        _ => "image-x-generic-symbolic",
    }
}
