//! Plays videos in the viewer.
//!
//! Clapper does the playing, and shows the picture in a widget that the viewer puts on its stage. The component itself is
//! the row of controls below it.

use std::{path::PathBuf, time::Duration};

use adw::{gio, glib, prelude::*};
use clapper_player::{MediaItem, Player, PlayerSeekMethod, PlayerState, VideoStream};
use clapper_player_gtk::prelude::AvExt;
use picha_core::special::is_slow_motion;
use relm4::{Component, ComponentParts, ComponentSender, RelmWidgetExt, adw, gtk};
use tracing::warn;

use crate::details::length;

/// Used until the video says how many frames it has for each second.
const DEFAULT_FRAME_RATE: f64 = 30.0;
/// How many frames a second look smooth. Slow motion has enough of them to be slowed down to this.
const SMOOTH_FRAME_RATE: f64 = 30.0;

/// How fast to play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speed {
    Normal,
    Half,
    /// A quarter, or slower if the video has the frames for it.
    Slow,
    Double,
    Quadruple,
    Octuple,
}

impl Speed {
    /// Those that are faster than normal.
    const FAST: [Self; 3] = [Self::Double, Self::Quadruple, Self::Octuple];

    /// The name of its button.
    fn name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Half => "half",
            Self::Slow => "slow",
            Self::Double => "double",
            Self::Quadruple => "quadruple",
            Self::Octuple => "octuple",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Self::Normal, Self::Half, Self::Slow]
            .into_iter()
            .chain(Self::FAST)
            .find(|speed| speed.name() == name)
    }

    /// How many times longer it takes than at normal speed.
    pub fn divisor(self, frame_rate: f64) -> f64 {
        match self {
            Self::Normal => 1.0,
            Self::Half => 2.0,
            Self::Slow => (frame_rate / SMOOTH_FRAME_RATE).round().max(4.0),
            Self::Double => 0.5,
            Self::Quadruple => 0.25,
            Self::Octuple => 0.125,
        }
    }
}

// The player reports each of these by itself, in any order.
#[expect(clippy::struct_excessive_bools)]
pub struct Video {
    surface: clapper_player_gtk::Video,
    player: Player,
    /// `None` while no video is open.
    path: Option<PathBuf>,
    /// In seconds. While seeking, this is where it is going.
    position: f64,
    /// In seconds, or 0 until it is known.
    duration: f64,
    frame_rate: Option<f64>,
    /// The stream that the frame rate is from, or that of the video before while this one is being opened.
    stream: Option<VideoStream>,
    /// The speed that the user chose for this video, if any.
    chosen_speed: Option<Speed>,
    /// Whether the video still has to start, which waits until its frame rate and with that its speed is known.
    is_starting: bool,
    is_playing: bool,
    is_seeking: bool,
    /// Where to go once the seek that is going on has ended.
    next_seek: Option<f64>,
    /// Whether the player was asked to pause, but hasn't yet. A seek has to wait for that, as the player can otherwise
    /// stop without ever saying so.
    is_pausing: bool,
    /// Where to go once it has paused, if not to where it stops.
    chosen_position: Option<f64>,
    /// The last position that was sent to the viewer.
    reported: Option<f64>,
    /// The button for `Speed::Slow`, as its label depends on the video.
    slow_toggle: adw::Toggle,
    speeds: adw::ToggleGroup,
    /// The buttons for `Speed::FAST`. They are only in `speeds` for a video that isn't slow motion, as that has too
    /// many frames to play even faster.
    fast_toggles: [adw::Toggle; 3],
}

#[derive(Debug)]
pub enum Input {
    /// Play this video from the start.
    Open(PathBuf),
    /// Stop, as something else is shown.
    Close,
    TogglePlaying,
    Pause,
    PreviousFrame,
    NextFrame,
    /// Save the frame that is shown as a photo. While playing, this only pauses, so that it can be seen first.
    SaveFrame,
    /// The slider was moved to this position, in seconds.
    Seek(f64),
    Speed(Speed),
    /// The player has something new to say about any of these.
    PositionChanged,
    StateChanged,
    DurationChanged,
    StreamChanged,
    SeekDone,
    Failed(String),
}

#[derive(Debug)]
pub enum Output {
    /// The video that is open is at this position, in seconds. While seeking, this is where it is going.
    Position(f64),
    /// What the video that is open turns out to be.
    Format {
        path: PathBuf,
        width: i32,
        height: i32,
        frame_rate: f64,
    },
    /// Save this frame as a photo.
    SaveFrame {
        path: PathBuf,
        /// Its number, counting from 0.
        frame: u32,
        /// The middle of the time it is shown.
        position: Duration,
    },
    /// This video can't be played.
    Unplayable(PathBuf),
    /// The picture was double-clicked.
    ToggleFullscreen,
}

#[relm4::component(pub)]
impl Component for Video {
    type Init = ();
    type Input = Input;
    type Output = Output;
    type CommandOutput = ();

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_spacing: 6,
            set_margin_horizontal: 12,
            set_margin_bottom: 12,
            add_css_class: "video-controls",

            gtk::Box {
                set_spacing: 12,

                gtk::Button {
                    set_focus_on_click: false,
                    add_css_class: "circular",
                    add_css_class: "suggested-action",
                    #[watch]
                    set_icon_name: if model.is_playing {
                        "media-playback-pause-symbolic"
                    } else {
                        "media-playback-start-symbolic"
                    },
                    #[watch]
                    set_tooltip_text: Some(if model.is_playing { "Pause" } else { "Play" }),
                    connect_clicked => Input::TogglePlaying,
                },
                gtk::Label {
                    // Digits of the same width, so that nothing moves while they change.
                    add_css_class: "numeric",
                    #[watch]
                    set_label: &time(model.position),
                },
                // A slider.
                gtk::Scale {
                    set_hexpand: true,
                    set_focus_on_click: false,
                    set_tooltip_text: Some("Position"),
                    #[watch]
                    set_range: (0.0, model.duration.max(0.1)),
                    #[watch]
                    set_value: model.position,
                    // Only sent when the user moves it, unlike `value-changed`.
                    connect_change_value[sender] => move |_, _, value| {
                        sender.input(Input::Seek(value));
                        glib::Propagation::Stop
                    },
                },
                gtk::Label {
                    add_css_class: "numeric",
                    add_css_class: "dim-label",
                    #[watch]
                    set_label: &time(model.duration),
                },
            },

            gtk::Box {
                set_spacing: 6,

                gtk::Button {
                    set_icon_name: "media-skip-backward-symbolic",
                    set_tooltip_text: Some("Previous Frame (,)"),
                    set_focus_on_click: false,
                    add_css_class: "flat",
                    connect_clicked => Input::PreviousFrame,
                },
                gtk::Button {
                    set_icon_name: "media-skip-forward-symbolic",
                    set_tooltip_text: Some("Next Frame (.)"),
                    set_focus_on_click: false,
                    add_css_class: "flat",
                    connect_clicked => Input::NextFrame,
                },
                gtk::Button {
                    set_label: "Save Frame",
                    #[watch]
                    set_tooltip_text: Some(if model.is_playing {
                        "Pause the video to save a frame"
                    } else {
                        "Save this frame as a photo in the library (S)"
                    }),
                    #[watch]
                    set_sensitive: !model.is_playing,
                    set_focus_on_click: false,
                    add_css_class: "flat",
                    connect_clicked => Input::SaveFrame,
                },
                gtk::Label {
                    set_xalign: 1.0,
                    set_hexpand: true,
                    set_margin_end: 6,
                    set_ellipsize: gtk::pango::EllipsizeMode::End,
                    add_css_class: "caption",
                    add_css_class: "dim-label",
                    #[watch]
                    set_label: &model.summary(),
                },
                // A row of buttons of which one is always chosen.
                #[local_ref]
                speeds -> adw::ToggleGroup {
                    add_css_class: "filters",
                    add: model.slow_toggle.clone(),
                    add = adw::Toggle {
                        set_name: Some(Speed::Half.name()),
                        set_label: Some("½"),
                        set_tooltip: "Half Speed",
                    },
                    add = adw::Toggle {
                        set_name: Some(Speed::Normal.name()),
                        set_label: Some("Normal"),
                    },
                    // Without this, showing the speed would count as choosing it.
                    #[watch]
                    #[block_signal(speed_chosen)]
                    set_active_name: Some(model.speed().name()),
                    connect_active_name_notify[sender] => move |group| {
                        let name = group.active_name();
                        if let Some(speed) = name.and_then(|name| Speed::from_name(&name)) {
                            sender.input(Input::Speed(speed));
                        }
                    } @speed_chosen,
                },
            },
        }
    }

    fn init((): (), root: Self::Root, sender: ComponentSender<Self>) -> ComponentParts<Self> {
        let surface = clapper_player_gtk::Video::new();
        surface.connect_toggle_fullscreen({
            let sender = sender.clone();
            // Only fails if the window has been closed.
            move |_| _ = sender.output(Output::ToggleFullscreen)
        });
        let player = surface
            .player()
            .expect("a video widget should have a player of its own");
        follow(&player, &sender);
        let model = Video {
            surface,
            player,
            path: None,
            position: 0.0,
            duration: 0.0,
            frame_rate: None,
            stream: None,
            chosen_speed: None,
            is_starting: false,
            is_playing: false,
            is_seeking: false,
            next_seek: None,
            is_pausing: false,
            chosen_position: None,
            reported: None,
            slow_toggle: adw::Toggle::builder()
                .name(Speed::Slow.name())
                .tooltip("Slow Motion")
                .build(),
            speeds: adw::ToggleGroup::new(),
            fast_toggles: Speed::FAST.map(|speed| {
                let times = 1.0 / speed.divisor(SMOOTH_FRAME_RATE);
                adw::Toggle::builder()
                    .name(speed.name())
                    .label(format!("{times}×"))
                    .tooltip(format!("{times} Times as Fast"))
                    .build()
            }),
        };
        let speeds = &model.speeds;
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        match input {
            Input::Open(path) => self.open(path, &sender),
            Input::Close => self.close(),
            // The player can still have something to say about the video that was open.
            _ if self.path.is_none() => {}
            Input::Pause => self.pause(),
            Input::TogglePlaying | Input::SaveFrame if self.is_playing => self.pause(),
            Input::TogglePlaying => {
                // At the end, the player would stay there.
                if self.frame() >= self.last_frame() {
                    self.seek(0.0);
                }
                self.is_pausing = false;
                if let Some(position) = self.chosen_position.take() {
                    self.seek(position);
                }
                self.player.play();
            }
            Input::PreviousFrame => self.show_frame(self.frame() - 1.0),
            // Much quicker than a seek, but only works from a standstill.
            Input::NextFrame if self.is_paused() && !self.is_seeking => self.player.advance_frame(),
            Input::NextFrame => self.show_frame(self.frame() + 1.0),
            Input::SaveFrame => self.save_frame(&sender),
            Input::Seek(position) => self.seek(position.clamp(0.0, self.duration)),
            Input::Speed(speed) => {
                self.chosen_speed = Some(speed);
                self.set_speed();
            }
            Input::PositionChanged => {
                if !self.is_seeking && !self.is_pausing {
                    self.position = self.player.position();
                }
            }
            Input::StateChanged => {
                let was_playing = self.is_playing || self.is_pausing;
                self.is_playing = self.player.state() == PlayerState::Playing;
                self.find_format(&sender);
                // The player stops with the next frame already on screen, one after the position that it gives.
                if was_playing && self.is_paused() {
                    self.is_pausing = false;
                    let chosen = self.chosen_position.take();
                    self.position = chosen.unwrap_or_else(|| self.player.position());
                    self.show_frame(self.frame());
                }
                // It is ready, but doesn't say how many frames it has.
                if self.is_paused() {
                    self.start();
                }
            }
            Input::DurationChanged => {
                if let Some(item) = self.player.queue().and_then(|queue| queue.current_item()) {
                    self.duration = item.duration();
                }
            }
            Input::StreamChanged => self.find_format(&sender),
            Input::SeekDone => {
                self.is_seeking = false;
                if let Some(position) = self.next_seek.take() {
                    self.seek(position);
                }
            }
            Input::Failed(reason) => {
                if let Some(path) = self.path.clone() {
                    warn!("could not play {}: {reason}", path.display());
                    self.close();
                    let _ = sender.output(Output::Unplayable(path));
                }
            }
        }
        if self.reported != Some(self.position) {
            self.reported = Some(self.position);
            let _ = sender.output(Output::Position(self.position));
        }
    }

    /// Runs when the viewer is closed. The player would otherwise go on until its widget is gone.
    fn shutdown(&mut self, _widgets: &mut Self::Widgets, _output: relm4::Sender<Output>) {
        self.close();
    }
}

/// Sends an input for something that the player reports. Unlike `ComponentSender::input`, it doesn't panic if the
/// component is gone, as the player's reports wait in a queue and can arrive after that.
fn report(sender: &ComponentSender<Video>, input: Input) {
    let _ = sender.input_sender().send(input);
}

/// Sends an input whenever something about the player changes.
fn follow(player: &Player, sender: &ComponentSender<Video>) {
    let on_change = |input: fn() -> Input| {
        let sender = sender.clone();
        move |_: &Player| report(&sender, input())
    };
    player.connect_position_notify(on_change(|| Input::PositionChanged));
    player.connect_state_notify(on_change(|| Input::StateChanged));
    player.connect_seek_done(on_change(|| Input::SeekDone));
    if let Some(streams) = player.video_streams() {
        let sender = sender.clone();
        streams.connect_current_stream_notify(move |_| report(&sender, Input::StreamChanged));
    }
    player.connect_missing_plugin({
        let sender = sender.clone();
        move |_, name, details| {
            // The sound or another track can also be what lacks a decoder, and the picture then still plays.
            if details.is_some_and(|details| details.contains("|decoder-video/")) {
                report(&sender, Input::Failed(format!("{name} is not installed")));
            }
        }
    });
    // The bindings have no function for this signal, as they don't know the types of its arguments. The last to use the
    // player can be one of its own threads, which then drops this closure. `connect_local` would panic there.
    let sender = sender.clone();
    player.connect("error", false, move |arguments| {
        let error = arguments
            .get(1)
            .and_then(|argument| argument.get::<glib::Error>().ok());
        let reason = error.map_or_else(|| "unknown error".to_owned(), |error| error.to_string());
        report(&sender, Input::Failed(reason));
        None
    });
}

impl Video {
    /// The widget with the picture.
    pub fn surface(&self) -> &clapper_player_gtk::Video {
        &self.surface
    }

    /// Whether it is paused near this position, in seconds.
    #[cfg(test)]
    pub fn is_settled_at(&self, position: f64) -> bool {
        self.is_paused()
            && !self.is_pausing
            && !self.is_seeking
            && (self.position - position).abs() < 0.1
    }

    /// The names of the speeds that can be chosen.
    #[cfg(test)]
    pub fn speed_names(&self) -> Vec<String> {
        let toggles = self.speeds.toggles();
        let toggles = (0..toggles.n_items()).filter_map(|index| toggles.item(index));
        toggles
            .filter_map(|toggle| Some(toggle.downcast::<adw::Toggle>().ok()?.name().into()))
            .collect()
    }

    fn open(&mut self, path: PathBuf, sender: &ComponentSender<Self>) {
        self.stream = current_stream(&self.player);
        self.close();
        let Some(queue) = self.player.queue() else {
            return;
        };
        let item = MediaItem::from_file(&gio::File::for_path(&path));
        item.connect_duration_notify({
            let sender = sender.clone();
            move |_| report(&sender, Input::DurationChanged)
        });
        self.path = Some(path);
        queue.add_item(&item);
        queue.select_item(Some(&item));
        self.label_slow_toggle();
        self.is_starting = true;
        self.player.pause();
    }

    /// Starts to play a video that was just opened.
    fn start(&mut self) {
        if std::mem::take(&mut self.is_starting) {
            self.set_speed();
            self.player.play();
        }
    }

    fn label_slow_toggle(&self) {
        let label = fraction(self.divisor(Speed::Slow));
        self.slow_toggle.set_label(Some(&label));
    }

    fn close(&mut self) {
        self.player.stop();
        if let Some(queue) = self.player.queue() {
            queue.clear();
        }
        self.path = None;
        self.position = 0.0;
        self.duration = 0.0;
        self.frame_rate = None;
        self.chosen_speed = None;
        self.is_starting = false;
        self.is_playing = false;
        self.is_seeking = false;
        self.next_seek = None;
        self.is_pausing = false;
        self.chosen_position = None;
    }

    fn pause(&mut self) {
        self.is_pausing |= self.player.state() == PlayerState::Playing;
        // While seeking, the player can say that it is at 0.
        if self.is_pausing && self.is_seeking {
            self.chosen_position = Some(self.position);
        }
        self.player.pause();
    }

    /// Goes to a position, exactly. Only one seek goes on at a time, and any that come in the meantime are skipped except
    /// for the last, as each can take a quarter of a second.
    fn seek(&mut self, position: f64) {
        self.position = position;
        if self.is_pausing {
            self.chosen_position = Some(position);
        } else if self.is_seeking {
            self.next_seek = Some(position);
        // It would never say that it is done.
        } else if self.is_paused() || self.player.state() == PlayerState::Playing {
            self.is_seeking = true;
            self.player
                .seek_custom(position, PlayerSeekMethod::Accurate);
        }
    }

    /// Stops at the frame with this number, or at the first or last if there is none.
    fn show_frame(&mut self, frame: f64) {
        self.pause();
        // The frame is settled now, so it isn't worked out again once the player has stopped.
        self.is_playing = false;
        let frame = frame.clamp(0.0, self.last_frame());
        self.seek(middle_of(frame, self.frame_rate()));
    }

    fn save_frame(&self, sender: &ComponentSender<Self>) {
        // Nothing is known about the frames yet.
        let Some(frame_rate) = self.frame_rate.filter(|_| self.duration > 0.0) else {
            return;
        };
        let frame = self.frame().clamp(0.0, self.last_frame());
        let Some(path) = self.path.clone() else {
            return;
        };
        let _ = sender.output(Output::SaveFrame {
            path,
            // A whole number that isn't negative, and far below the limit.
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            frame: frame as u32,
            position: Duration::from_secs_f64(middle_of(frame, frame_rate)),
        });
    }

    /// Adds or removes the buttons for the fast speeds, once it is known whether the video is slow motion.
    fn offer_fast_speeds(&self) {
        let is_fit = self.frame_rate.is_some_and(|rate| !is_slow_motion(rate));
        for toggle in &self.fast_toggles {
            let is_there = self.speeds.toggle_by_name(&toggle.name()).is_some();
            if is_fit && !is_there {
                self.speeds.add(toggle.clone());
            } else if !is_fit && is_there {
                self.speeds.remove(toggle);
            }
        }
    }

    /// Slow motion is slow unless the user chose otherwise.
    fn speed(&self) -> Speed {
        self.chosen_speed.unwrap_or_else(|| {
            if self.frame_rate.is_some_and(is_slow_motion) {
                Speed::Slow
            } else {
                Speed::Normal
            }
        })
    }

    fn set_speed(&self) {
        self.player.set_speed(1.0 / self.divisor(self.speed()));
        // Slowed down or sped up, it is mostly noise.
        self.player.set_mute(self.speed() != Speed::Normal);
    }

    /// Finds the size and frame rate, once the player knows them, and with that the speed to start at.
    fn find_format(&mut self, sender: &ComponentSender<Self>) {
        let stream = current_stream(&self.player);
        // Until it has opened the next video, the player still has the stream of the one before.
        if stream == self.stream {
            return;
        }
        let (Some(stream), Some(path)) = (stream, self.path.clone()) else {
            return;
        };
        let frame_rate = stream.fps();
        if frame_rate <= 0.0 {
            return;
        }
        self.frame_rate = Some(frame_rate);
        self.label_slow_toggle();
        self.offer_fast_speeds();
        self.set_speed();
        self.start();
        let _ = sender.output(Output::Format {
            path,
            width: stream.width(),
            height: stream.height(),
            frame_rate,
        });
        self.stream = Some(stream);
    }

    fn is_paused(&self) -> bool {
        self.player.state() == PlayerState::Paused
    }

    fn frame_rate(&self) -> f64 {
        self.frame_rate.unwrap_or(DEFAULT_FRAME_RATE)
    }

    fn divisor(&self, speed: Speed) -> f64 {
        speed.divisor(self.frame_rate())
    }

    /// The number of the frame that is shown, counting from 0.
    fn frame(&self) -> f64 {
        frame_at(self.position, self.frame_rate())
    }

    fn last_frame(&self) -> f64 {
        ((self.duration * self.frame_rate()).round() - 1.0).max(0.0)
    }

    /// Whether there is sound, and how long playing it takes.
    fn summary(&self) -> String {
        let has_sound = self
            .player
            .audio_streams()
            .is_some_and(|streams| streams.n_streams() > 0);
        let sound = match self.speed() {
            _ if !has_sound => "No sound",
            Speed::Normal => "With sound",
            Speed::Half | Speed::Slow => "No sound when slowed",
            Speed::Double | Speed::Quadruple | Speed::Octuple => "No sound when sped up",
        };
        let length = length(self.duration * self.divisor(self.speed()));
        format!("{sound} · plays for {length}")
    }
}

fn current_stream(player: &Player) -> Option<VideoStream> {
    player.video_streams()?.current_stream().and_downcast()
}

/// The number of the frame at a position in seconds, counting from 0.
fn frame_at(position: f64, frame_rate: f64) -> f64 {
    // The start of a frame can come out just below it.
    (position * frame_rate + 0.1).floor()
}

/// The position to seek to for a frame. Its start could be rounded to the frame before.
fn middle_of(frame: f64, frame_rate: f64) -> f64 {
    (frame + 0.5) / frame_rate
}

/// Writes a position as in "0:02.1".
pub fn time(seconds: f64) -> String {
    let tenths = (seconds.max(0.0) * 10.0).floor();
    let minutes = (tenths / 600.0).floor();
    format!("{minutes}:{:04.1}", (tenths - minutes * 600.0) / 10.0)
}

/// Writes one part out of this many.
fn fraction(divisor: f64) -> String {
    if divisor <= 4.0 {
        "¼".to_owned()
    } else {
        format!("1/{divisor}")
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use relm4::ComponentController;

    use super::*;

    #[test]
    #[ignore = "needs a desktop, and the path of a video in `PICHA_TEST_VIDEO`"]
    fn can_be_closed_while_it_plays() {
        let path = PathBuf::from(std::env::var_os("PICHA_TEST_VIDEO").unwrap());
        adw::init().unwrap();
        clapper_player::init().unwrap();
        let window = adw::Window::new();
        window.present();
        let run_for = |time: Duration| {
            let start = Instant::now();
            while start.elapsed() < time {
                glib::MainContext::default().iteration(false);
            }
        };
        for round in 0..40 {
            let video = Video::builder().launch(()).detach();
            window.set_content(Some(video.widget()));
            video.emit(Input::Open(path.clone()));
            let start = Instant::now();
            while video.model().position < 0.1 {
                glib::MainContext::default().iteration(false);
                assert!(start.elapsed().as_secs() < 15, "plays");
            }
            // Lets the player report something that isn't handled before the video is closed.
            std::thread::sleep(Duration::from_millis(20 + 3 * round));
            // Doesn't keep the player, so that whichever thread is the last to use it has to clean it up.
            let player = video.model().player.downgrade();
            window.set_content(None::<&gtk::Widget>);
            drop(video);
            run_for(Duration::from_millis(300));
            assert!(player.upgrade().is_none(), "the player is gone");
        }
    }

    #[test]
    fn slows_down_to_a_smooth_frame_rate() {
        assert_eq!(fraction(Speed::Slow.divisor(29.97)), "¼");
        assert_eq!(fraction(Speed::Slow.divisor(119.88)), "¼");
        assert_eq!(fraction(Speed::Slow.divisor(359.64)), "1/12");
    }

    #[test]
    fn every_speed_has_a_name_of_its_own() {
        for speed in [Speed::Normal, Speed::Half, Speed::Slow]
            .into_iter()
            .chain(Speed::FAST)
        {
            assert_eq!(Speed::from_name(speed.name()), Some(speed));
        }
        assert_eq!(Speed::from_name("warp"), None);
    }

    #[test]
    fn finds_every_frame_from_its_start_and_its_middle() {
        for frame_rate in [29.97, 120_000.0 / 1001.0, 360.0] {
            for frame in (0..5000).map(f64::from) {
                let is_found = |position| (frame_at(position, frame_rate) - frame).abs() < 0.5;
                assert!(is_found(frame / frame_rate), "{frame}");
                assert!(is_found(middle_of(frame, frame_rate)), "{frame}");
            }
        }
    }

    #[test]
    fn writes_positions() {
        assert_eq!(time(2.19), "0:02.1");
        assert_eq!(time(75.0), "1:15.0");
        assert_eq!(time(59.99), "0:59.9");
        assert_eq!(time(-1.0), "0:00.0");
    }
}
