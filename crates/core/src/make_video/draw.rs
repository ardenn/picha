//! Drawing the telemetry with cairo: only lines and text, each with a thin dark edge that shows on any video.
//!
//! Sizes are for a video of 1080 lines, and are scaled for others.

use std::f64::consts::TAU;

use cairo::{Context, Error, FontSlant, FontWeight, Format, ImageSurface, LineCap, LineJoin};

use super::ride::{Moment, Place, Ride};

/// Falls back to the default font of the system where it isn't installed.
const FONT: &str = "Adwaita Sans";
const WHITE: Colour = Colour(1.0, 1.0, 1.0);

/// The space for the outline of the way, from the top left.
const OUTLINE: (f64, f64) = (340.0, 230.0);
/// Around it, for the edges and the dot.
const MARGIN: f64 = 24.0;
const OUTLINE_WIDTH: f64 = 7.0;
/// How long the parts of a broken line are, and what is between them.
const DASHES: [f64; 2] = [7.0, 8.0];
/// A gap that is shorter than this looks better closed.
const SHORT_GAP: f64 = 22.0;
/// Points of the way that are closer together than this are left out.
const DETAIL: f64 = 1.5;

const READINGS: (f64, f64) = (1060.0, 360.0);
const RADIUS: f64 = 172.0;
const ARC_WIDTH: f64 = 15.0;
const ARC_DOT: f64 = 16.0;
/// The arc starts at the lower left and ends at the lower right, in degrees clockwise from the right.
const ARC: (f64, f64) = (160.0, 380.0);

/// Red, green and blue, from 0 to 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Colour(pub f64, pub f64, pub f64);

/// What isn't white.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Colours {
    /// The part of the way that is done, and the speed on the arc.
    pub line: Colour,
    /// The dots, for where the camera is.
    pub dot: Colour,
}

impl Default for Colours {
    fn default() -> Self {
        Self {
            line: Colour(0.30, 0.72, 1.0),
            dot: Colour(1.0, 0.60, 0.16),
        }
    }
}

/// A part of the picture with something on it. The rest doesn't have to be drawn or blended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Panel {
    /// The way that the camera went, at the top left.
    Outline,
    /// The speed, with the distance and altitude beside it, at the bottom.
    Readings,
}

/// Where a panel is in the video, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Area {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Panel {
    pub fn area(self, width: i32, height: i32) -> Area {
        let scale = scale(width, height);
        // Colours are stored for two by two pixels, so odd numbers would blur them.
        #[expect(clippy::cast_possible_truncation, reason = "videos aren't that large")]
        let even = |length: f64| (length * scale / 2.0).ceil() as i32 * 2;
        match self {
            Self::Outline => Area {
                x: even(64.0 - MARGIN),
                y: even(60.0 - MARGIN),
                width: even(OUTLINE.0 + 2.0 * MARGIN),
                height: even(OUTLINE.1 + 2.0 * MARGIN),
            },
            Self::Readings => {
                let area = (even(READINGS.0).min(width), even(READINGS.1).min(height));
                Area {
                    x: (width - area.0) / 4 * 2,
                    y: (height - area.1) / 2 * 2,
                    width: area.0,
                    height: area.1,
                }
            }
        }
    }
}

/// How much larger everything is than in a video of 1080 lines.
fn scale(width: i32, height: i32) -> f64 {
    f64::from(width.min(height)) / 1080.0
}

/// Draws a panel for a video of this size. Returns its pixels: blue, green, red and opacity, a byte each, with the
/// colours already multiplied by the opacity.
pub(super) fn draw(
    panel: Panel,
    (width, height): (i32, i32),
    ride: &Ride,
    moment: &Moment,
    colours: Colours,
) -> Result<Vec<u8>, Error> {
    let area = panel.area(width, height);
    let mut surface = ImageSurface::create(Format::ARgb32, area.width, area.height)?;
    let context = Context::new(&surface)?;
    let scale = scale(width, height);
    context.scale(scale, scale);
    context.set_line_join(LineJoin::Round);
    context.set_line_cap(LineCap::Round);
    match panel {
        Panel::Outline => draw_outline(&context, ride, moment, colours)?,
        Panel::Readings => {
            context.translate(f64::from(area.width) / scale / 2.0, READINGS.1 - 168.0);
            draw_readings(&context, moment, colours)?;
        }
    }
    drop(context);
    // Each pixel has 4 bytes, so rows are never filled up.
    let pixels = surface.data().map_err(|_| Error::SurfaceFinished)?.to_vec();
    Ok(pixels)
}

fn draw_outline(
    context: &Context,
    ride: &Ride,
    moment: &Moment,
    colours: Colours,
) -> Result<(), Error> {
    let Some((low, high)) = ride.bounds() else {
        return Ok(());
    };
    // One that goes straight north or east has no width or height.
    let zoom = f64::min(
        OUTLINE.0 / (high.east - low.east).max(1.0),
        OUTLINE.1 / (high.north - low.north).max(1.0),
    );
    let put = |place: Place| {
        (
            MARGIN + (place.east - low.east) * zoom,
            MARGIN + (high.north - place.north) * zoom,
        )
    };
    let here = moment.place.map(put);
    let now = moment.time;
    let lines: Vec<Vec<(f64, (f64, f64))>> = ride
        .stretches
        .iter()
        .map(|stretch| {
            let mut line: Vec<(f64, (f64, f64))> = Vec::new();
            for node in stretch {
                let next = put(node.place);
                if line
                    .last()
                    .is_none_or(|(_, last)| away(*last, next) >= DETAIL)
                {
                    line.push((node.time, next));
                }
            }
            // A gap starts exactly where the GPS was lost.
            line.extend(stretch.last().map(|node| (node.time, put(node.place))));
            line
        })
        .collect();

    // One edge below everything, so that it isn't seen where the way crosses itself.
    context.push_group();
    context.set_source_rgb(0.0, 0.0, 0.0);
    context.set_line_width(OUTLINE_WIDTH + 5.0);
    for line in &lines {
        trace(context, line.iter().map(|(_, place)| *place));
        context.stroke()?;
    }
    context.pop_group_to_source()?;
    context.paint_with_alpha(0.42)?;

    for (colour, until) in [(WHITE, f64::INFINITY), (colours.line, now)] {
        set_colour(context, colour, 1.0);
        for (index, line) in lines.iter().enumerate() {
            let done = line.iter().take_while(|(time, _)| *time <= until);
            let mut done: Vec<_> = done.map(|(_, place)| *place).collect();
            // Up to the dot, which is usually between two points.
            if done.len() < line.len() && !done.is_empty() {
                done.extend(here);
            }
            context.set_line_width(OUTLINE_WIDTH);
            trace(context, done.into_iter());
            context.stroke()?;

            let next = lines.get(index + 1).and_then(|next| next.first());
            if let (Some((_, from)), Some((time, to))) = (line.last(), next)
                && *time <= until
            {
                if away(*from, *to) >= SHORT_GAP {
                    context.set_line_width(OUTLINE_WIDTH * 0.7);
                    context.set_line_cap(LineCap::Butt);
                    context.set_dash(&DASHES, 0.0);
                }
                trace(context, [*from, *to].into_iter());
                context.stroke()?;
                context.set_line_cap(LineCap::Round);
                context.set_dash(&[], 0.0);
            }
        }
    }
    match here {
        Some(here) => draw_dot(context, here, 11.0, colours.dot),
        None => Ok(()),
    }
}

/// Draws around the middle of the arc.
fn draw_readings(context: &Context, moment: &Moment, colours: Colours) -> Result<(), Error> {
    let (start, end) = (ARC.0.to_radians(), ARC.1.to_radians());
    let arc = |to: f64, width: f64| {
        context.new_path();
        context.arc(0.0, 0.0, RADIUS, start, to);
        context.set_line_width(width);
        context.stroke()
    };
    context.set_source_rgba(0.0, 0.0, 0.0, 0.42);
    arc(end, ARC_WIDTH + 5.0)?;
    let opacity = if moment.speed.is_some() { 0.6 } else { 0.4 };
    set_colour(context, WHITE, opacity);
    arc(end, ARC_WIDTH)?;
    if let Some(speed) = moment.speed {
        let to = start + (end - start) * speed;
        set_colour(context, colours.line, 1.0);
        arc(to, ARC_WIDTH)?;
        draw_dot(
            context,
            (RADIUS * to.cos(), RADIUS * to.sin()),
            ARC_DOT,
            colours.dot,
        )?;
    }

    let texts = &moment.texts;
    let bold = FontWeight::Bold;
    let normal = FontWeight::Normal;
    write(
        context,
        &texts.heading,
        (0.0, -84.0),
        34.0,
        bold,
        Align::Centre,
    )?;
    write(
        context,
        &texts.speed,
        (0.0, 50.0),
        168.0,
        bold,
        Align::Centre,
    )?;
    write(context, "km/h", (0.0, 100.0), 30.0, normal, Align::Centre)?;
    let side = RADIUS + 70.0;
    for (value, name, x, align) in [
        (&texts.distance, "Distance", -side, Align::Right),
        (&texts.altitude, "Altitude", side, Align::Left),
    ] {
        write(context, value, (x, 36.0), 60.0, bold, align)?;
        write(context, name, (x, 74.0), 26.0, normal, align)?;
    }
    Ok(())
}

/// Which part of a text is at the given place.
#[derive(Clone, Copy)]
enum Align {
    Left,
    Centre,
    Right,
}

fn write(
    context: &Context,
    text: &str,
    (x, y): (f64, f64),
    size: f64,
    weight: FontWeight,
    align: Align,
) -> Result<(), Error> {
    context.select_font_face(FONT, FontSlant::Normal, weight);
    context.set_font_size(size);
    let width = context.text_extents(text)?.x_advance();
    let x = match align {
        Align::Left => x,
        Align::Centre => x - width / 2.0,
        Align::Right => x - width,
    };
    context.new_path();
    context.move_to(x, y);
    context.text_path(text);
    // Wide and faint to narrow and dark, which looks like a soft shadow.
    for (width, opacity) in [(10.0, 0.07), (6.0, 0.13), (3.0, 0.38)] {
        context.set_source_rgba(0.0, 0.0, 0.0, opacity);
        context.set_line_width(width);
        context.stroke_preserve()?;
    }
    set_colour(context, WHITE, 1.0);
    context.fill()
}

fn draw_dot(
    context: &Context,
    (x, y): (f64, f64),
    radius: f64,
    colour: Colour,
) -> Result<(), Error> {
    let disc = |radius: f64| {
        context.new_path();
        context.arc(x, y, radius, 0.0, TAU);
        context.fill()
    };
    context.set_source_rgba(0.0, 0.0, 0.0, 0.4);
    disc(radius + 6.0)?;
    set_colour(context, WHITE, 1.0);
    disc(radius + 3.5)?;
    set_colour(context, colour, 1.0);
    disc(radius)
}

fn set_colour(context: &Context, Colour(red, green, blue): Colour, opacity: f64) {
    context.set_source_rgba(red, green, blue, opacity);
}

fn trace(context: &Context, places: impl Iterator<Item = (f64, f64)>) {
    context.new_path();
    for (x, y) in places {
        context.line_to(x, y);
    }
}

fn away(from: (f64, f64), to: (f64, f64)) -> f64 {
    (to.0 - from.0).hypot(to.1 - from.1)
}

#[cfg(test)]
mod tests {
    use super::{super::ride::tests::stretches, *};

    const SIZE: (i32, i32) = (1920, 1080);

    /// How many pixels of a panel have about this colour, and are opaque.
    fn count(panel: Panel, time: f64, Colour(red, green, blue): Colour) -> usize {
        let ride = Ride::new(&stretches(), 1).unwrap();
        let pixels = draw(panel, SIZE, &ride, &ride.at(time), Colours::default()).unwrap();
        let area = panel.area(SIZE.0, SIZE.1);
        assert_eq!(
            pixels.len(),
            usize::try_from(area.width * area.height * 4).unwrap()
        );
        let is_near = |value: u8, wanted: f64| (f64::from(value) / 255.0 - wanted).abs() < 0.02;
        let pixels = pixels.as_chunks::<4>().0.iter();
        pixels
            .filter(|[b, g, r, a]| {
                *a == 255 && is_near(*r, red) && is_near(*g, green) && is_near(*b, blue)
            })
            .count()
    }

    #[test]
    fn the_line_grows_along_the_way() {
        let line = Colours::default().line;
        let counts = [1.0, 5.0, 10.0, 15.0].map(|time| count(Panel::Outline, time, line));
        assert_eq!(counts[0], 0);
        assert!(counts.is_sorted_by(|a, b| a < b), "{counts:?}");
    }

    #[test]
    fn the_arc_is_empty_while_the_gps_is_lost() {
        let Colours { line, dot } = Colours::default();
        assert!(count(Panel::Readings, 7.0, line) > 1000);
        assert!(count(Panel::Readings, 7.0, dot) > 100);
        assert_eq!(count(Panel::Readings, 10.0, line), 0);
        assert_eq!(count(Panel::Readings, 10.0, dot), 0);
    }

    #[test]
    fn panels_fit_in_the_video() {
        for (width, height) in [
            (5312, 2988),
            (3840, 2160),
            (2160, 3840),
            (1920, 1080),
            (66, 48),
        ] {
            for panel in [Panel::Outline, Panel::Readings] {
                let area = panel.area(width, height);
                assert!(area.x >= 0 && area.x + area.width <= width, "{area:?}");
                assert!(area.y >= 0 && area.y + area.height <= height, "{area:?}");
                assert!(
                    [area.x, area.y, area.width, area.height]
                        .iter()
                        .all(|n| n % 2 == 0)
                );
            }
        }
    }
}
