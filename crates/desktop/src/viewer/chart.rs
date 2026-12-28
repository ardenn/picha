//! A chart of one value over the time of a video, which can be clicked to go there.

use std::{cell::RefCell, rc::Rc};

use adw::prelude::*;
use picha_telemetry::series::Series;
use relm4::{
    adw,
    gtk::{self, cairo, gdk},
};

/// The height of the drawing, in pixels.
const HEIGHT: i32 = 76;
/// The value shown is the average over this many seconds before and after the playhead.
const AROUND: f64 = 0.25;
/// A line is broken where there is nothing for this many seconds, or for `MAX_EMPTY_COLUMNS` if that is longer.
const MAX_GAP: f64 = 2.0;
/// In a long video, what is drawn for one column can be further than `MAX_GAP` from what is drawn for the next.
const MAX_EMPTY_COLUMNS: f64 = 3.0;

/// What a chart is about, and how it looks.
pub struct Kind {
    pub title: &'static str,
    /// For the light and the dark style.
    pub colours: [&'static str; 2],
    /// Writes a value with its unit.
    pub write: fn(f64) -> String,
    /// Whether the bottom is zero, rather than the lowest value.
    pub starts_at_zero: bool,
    /// The least that the chart covers from bottom to top, so that noise doesn't look like much.
    pub least_range: f64,
}

pub struct Chart {
    pub widget: gtk::Box,
    kind: Rc<Kind>,
    value: gtk::Label,
    highest: gtk::Label,
    lowest: gtk::Label,
    area: gtk::DrawingArea,
    /// Shared with the functions that GTK calls to draw it and to show tooltips.
    contents: Rc<RefCell<Contents>>,
}

#[derive(Default)]
struct Contents {
    series: Series,
    /// Only what makes a difference at this width, as there can be hundreds of thousands of values.
    thinned: Option<(i32, Series)>,
    /// The values at the bottom and the top.
    range: (f64, f64),
    /// In seconds.
    duration: f64,
    position: f64,
}

impl Chart {
    /// Calls `on_seek` with a time in seconds when the user clicks on the chart or drags over it.
    pub fn new(kind: Kind, on_seek: impl Fn(f64) + 'static) -> Self {
        let kind = Rc::new(kind);
        let contents: Rc<RefCell<Contents>> = Rc::default();
        // A widget to draw on.
        let area = gtk::DrawingArea::builder()
            .content_height(HEIGHT)
            .hexpand(true)
            .has_tooltip(true)
            .build();
        area.set_cursor_from_name(Some("pointer"));
        area.set_draw_func({
            let (kind, contents) = (Rc::clone(&kind), Rc::clone(&contents));
            move |area, context, width, height| {
                let mut contents = contents.borrow_mut();
                // Only fails if the surface is gone, and then there is nothing to see either.
                let _ = contents.draw(&kind, area, context, width, height);
            }
        });
        area.connect_query_tooltip({
            let (kind, contents) = (Rc::clone(&kind), Rc::clone(&contents));
            move |area, x, _, _, tooltip| {
                let contents = contents.borrow();
                let time = contents.time_at(x.into(), area.width());
                let Some(value) = contents.series.around(time, AROUND) else {
                    return false;
                };
                let text = format!("{} at {}", (kind.write)(value), super::video::time(time));
                tooltip.set_text(Some(&text));
                true
            }
        });
        area.add_controller(follow_drags(&area, &contents, on_seek));

        let heading = gtk::Label::builder().label(kind.title).xalign(0.0).build();
        heading.add_css_class("caption-heading");
        heading.set_hexpand(true);
        let value = label("caption");
        let (highest, lowest) = (label("chart-limit"), label("chart-limit"));
        for (label, align) in [(&highest, gtk::Align::Start), (&lowest, gtk::Align::End)] {
            label.set_halign(gtk::Align::Start);
            label.set_valign(align);
            // Clicks go to the chart below.
            label.set_can_target(false);
        }
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        top.append(&heading);
        top.append(&value);
        // Draws widgets on top of its child, which decides the size.
        let plot = gtk::Overlay::builder().child(&area).build();
        plot.add_overlay(&highest);
        plot.add_overlay(&lowest);
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 4);
        widget.add_css_class("card");
        widget.add_css_class("chart");
        widget.append(&top);
        widget.append(&plot);
        Self {
            widget,
            kind,
            value,
            highest,
            lowest,
            area,
            contents,
        }
    }

    pub fn show(&self, series: Series, duration: f64) {
        let kind = &self.kind;
        let limits = series.range().map(|(low, high)| {
            let low = if kind.starts_at_zero { 0.0 } else { low };
            (low, high.max(low + kind.least_range))
        });
        let write = |limit: Option<f64>| limit.map(kind.write).unwrap_or_default();
        self.highest.set_label(&write(limits.map(|(_, high)| high)));
        self.lowest.set_label(&write(limits.map(|(low, _)| low)));
        self.contents.replace(Contents {
            series,
            thinned: None,
            range: limits.unwrap_or_default(),
            duration,
            position: 0.0,
        });
        self.set_position(0.0);
    }

    /// Moves the playhead to this time, in seconds.
    pub fn set_position(&self, position: f64) {
        self.contents.borrow_mut().position = position;
        self.value.set_label(&self.text());
        self.area.queue_draw();
    }

    /// The value at the playhead.
    pub fn text(&self) -> String {
        let contents = self.contents.borrow();
        contents
            .series
            .around(contents.position, AROUND)
            .map_or_else(|| "–".to_owned(), self.kind.write)
    }
}

fn label(class: &str) -> gtk::Label {
    let label = gtk::Label::new(None);
    label.add_css_class(class);
    label.add_css_class("dim-label");
    // Digits of the same width, so that nothing moves while they change.
    label.add_css_class("numeric");
    label
}

fn follow_drags(
    area: &gtk::DrawingArea,
    contents: &Rc<RefCell<Contents>>,
    on_seek: impl Fn(f64) + 'static,
) -> gtk::GestureDrag {
    let gesture = gtk::GestureDrag::new();
    let seek = {
        let (area, contents) = (area.downgrade(), Rc::clone(contents));
        Rc::new(move |x: f64| {
            if let Some(area) = area.upgrade() {
                let time = contents.borrow().time_at(x, area.width());
                on_seek(time);
            }
        })
    };
    gesture.connect_drag_begin({
        let seek = Rc::clone(&seek);
        move |_, x, _| seek(x)
    });
    gesture.connect_drag_update(move |gesture, by, _| {
        if let Some((x, _)) = gesture.start_point() {
            seek(x + by);
        }
    });
    gesture
}

impl Contents {
    fn time_at(&self, x: f64, width: i32) -> f64 {
        (x / f64::from(width.max(1))).clamp(0.0, 1.0) * self.duration
    }

    fn draw(
        &mut self,
        kind: &Kind,
        area: &gtk::DrawingArea,
        context: &cairo::Context,
        width: i32,
        height: i32,
    ) -> Result<(), cairo::Error> {
        let text = area.color();
        let (across, down) = (f64::from(width), f64::from(height));
        // Three lines, to compare heights by.
        set_colour(context, &text, 0.1);
        context.set_line_width(1.0);
        for line in 1..=3 {
            // Halfway between two pixels, or it would be spread over both.
            let y = (down * f64::from(line) / 4.0).round() + 0.5;
            context.move_to(0.0, y);
            context.line_to(across, y);
        }
        context.stroke()?;
        if self.duration <= 0.0 {
            return Ok(());
        }

        if self.thinned.as_ref().is_none_or(|(at, _)| *at != width) {
            let columns = u32::try_from(width).unwrap_or(1);
            self.thinned = Some((width, self.series.thinned(self.duration, columns)));
        }
        let (low, high) = self.range;
        let x = |time: f64| time / self.duration * across;
        // Leaves room for half the width of the line at the top and the bottom.
        let y =
            |value: f64| down - 1.0 - (value - low) / (high - low).max(f64::EPSILON) * (down - 2.0);
        let [light, dark] = kind.colours;
        let is_dark = adw::StyleManager::default().is_dark();
        let colour = gdk::RGBA::parse(if is_dark { dark } else { light }).unwrap_or(text);
        context.set_line_join(cairo::LineJoin::Round);
        let max_gap = MAX_GAP.max(MAX_EMPTY_COLUMNS * self.duration / across);
        let pieces = self.thinned.iter().flat_map(|(_, series)| series.pieces());
        for line in pieces.flat_map(|piece| piece.chunk_by(|a, b| b.0 - a.0 <= max_gap)) {
            let [(start, _), .., (end, _)] = line else {
                continue;
            };
            let trace = || {
                for (time, value) in line {
                    context.line_to(x(*time), y(*value));
                }
            };
            context.move_to(x(*start), down);
            trace();
            context.line_to(x(*end), down);
            context.close_path();
            set_colour(context, &colour, 0.12);
            context.fill()?;
            trace();
            set_colour(context, &colour, 1.0);
            context.set_line_width(1.5);
            context.stroke()?;
        }

        // The playhead.
        let x = x(self.position).clamp(1.0, across - 1.0);
        context.move_to(x, 0.0);
        context.line_to(x, down);
        set_colour(context, &text, 1.0);
        context.set_line_width(1.5);
        context.stroke()
    }
}

fn set_colour(context: &cairo::Context, colour: &gdk::RGBA, opacity: f64) {
    let [red, green, blue] = [colour.red(), colour.green(), colour.blue()].map(f64::from);
    context.set_source_rgba(red, green, blue, opacity);
}
