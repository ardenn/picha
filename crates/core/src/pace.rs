//! How fast bytes are moving, and how long the rest will take.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// How far back the speed looks. Long enough to even out the gaps between small files.
const WINDOW: Duration = Duration::from_secs(15);
/// The speed isn't known until it has been measured for this long.
const SHORTEST: Duration = Duration::from_secs(2);

/// Measures the speed of late, from bytes as they are moved. The default hasn't started, so its speed isn't known.
#[derive(Debug, Default)]
pub struct Pace {
    /// Everything that was moved so far.
    moved: u64,
    /// What `moved` was at some earlier moments, oldest first.
    samples: VecDeque<(Instant, u64)>,
    /// When it was paused, if it is.
    paused: Option<Instant>,
}

impl Pace {
    /// Starts measuring at `now`.
    #[must_use]
    pub fn start(now: Instant) -> Self {
        let mut pace = Self::default();
        pace.restart(now);
        pace
    }

    /// Forgets the speed. To be called when a pause ends, as the pause would count as slow.
    pub fn restart(&mut self, now: Instant) {
        self.samples.clear();
        self.samples.push_back((now, self.moved));
    }

    /// Stops the clock at `now`, for a step that moves nothing. The speed stays what it was until [`resume`](Self::resume).
    pub fn pause(&mut self, now: Instant) {
        self.paused.get_or_insert(now);
    }

    /// Carries on after [`pause`](Self::pause), as if no time had passed in between.
    pub fn resume(&mut self, now: Instant) {
        if let Some(paused) = self.paused.take() {
            let gap = now.duration_since(paused);
            for (at, _) in &mut self.samples {
                *at += gap;
            }
        }
    }

    /// Takes in that this many more bytes had been moved by `now`.
    pub fn add(&mut self, bytes: u64, now: Instant) {
        self.moved += bytes;
        self.samples.push_back((now, self.moved));
        // The first one is kept until the second is old enough to take its place.
        while self
            .samples
            .get(1)
            .is_some_and(|(at, _)| now.duration_since(*at) >= WINDOW)
        {
            self.samples.pop_front();
        }
    }

    /// Bytes a second of late, or `None` if that isn't known yet or nothing moves.
    #[must_use]
    pub fn speed(&self, now: Instant) -> Option<u64> {
        let now = self.paused.unwrap_or(now);
        let (since, before) = self.samples.front()?;
        let elapsed = now.duration_since(*since);
        if elapsed < SHORTEST {
            return None;
        }
        let millis = u64::try_from(elapsed.as_millis()).ok()?;
        let speed = (self.moved - before).saturating_mul(1000) / millis;
        (speed > 0).then_some(speed)
    }

    /// How long this many bytes will take at the current speed, if that is known.
    #[must_use]
    pub fn time_for(&self, bytes: u64, now: Instant) -> Option<Duration> {
        let speed = self.speed(now)?;
        Some(Duration::from_secs(bytes.div_ceil(speed)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn has_no_speed_until_it_has_measured_for_a_while() {
        let start = Instant::now();
        let mut pace = Pace::start(start);
        pace.add(100, start + seconds(1));
        assert_eq!(pace.speed(start + seconds(1)), None);
        pace.add(100, start + seconds(2));
        assert_eq!(pace.speed(start + seconds(2)), Some(100));
    }

    #[test]
    fn has_no_speed_before_it_starts() {
        assert_eq!(Pace::default().speed(Instant::now()), None);
    }

    #[test]
    fn slows_down_while_nothing_moves() {
        let start = Instant::now();
        let mut pace = Pace::start(start);
        pace.add(1000, start + seconds(5));
        assert_eq!(pace.speed(start + seconds(5)), Some(200));
        assert_eq!(pace.speed(start + seconds(10)), Some(100));
    }

    #[test]
    fn a_pause_does_not_change_the_speed() {
        let start = Instant::now();
        let mut pace = Pace::start(start);
        pace.add(400, start + seconds(4));
        pace.pause(start + seconds(4));
        // Only the first call counts.
        pace.pause(start + seconds(50));
        assert_eq!(pace.speed(start + seconds(60)), Some(100));
        pace.resume(start + seconds(60));
        assert_eq!(pace.speed(start + seconds(60)), Some(100));
        pace.add(400, start + seconds(64));
        assert_eq!(pace.speed(start + seconds(64)), Some(100));
    }

    #[test]
    fn forgets_what_was_long_ago() {
        let start = Instant::now();
        let mut pace = Pace::start(start);
        for second in 1..=10 {
            pace.add(100, start + seconds(second));
        }
        for second in 11..=30 {
            pace.add(300, start + seconds(second));
        }
        assert_eq!(pace.speed(start + seconds(30)), Some(300));
        assert!(pace.samples.len() <= 17);
    }

    #[test]
    fn rounds_the_time_up() {
        let start = Instant::now();
        let mut pace = Pace::start(start);
        pace.add(400, start + seconds(4));
        let later = start + seconds(4);
        assert_eq!(pace.time_for(250, later), Some(seconds(3)));
        assert_eq!(pace.time_for(0, later), Some(seconds(0)));
    }
}
