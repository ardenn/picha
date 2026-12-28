//! Values over the time of a video, to draw as a chart.

/// Values in the order of their times, in one or more pieces with nothing in between.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Series {
    /// Each value comes with its time in the video, in seconds.
    pieces: Vec<Vec<(f64, f64)>>,
}

impl Series {
    #[must_use]
    pub fn new(pieces: Vec<Vec<(f64, f64)>>) -> Self {
        Self { pieces }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pieces.iter().all(Vec::is_empty)
    }

    #[must_use]
    pub fn pieces(&self) -> &[Vec<(f64, f64)>] {
        &self.pieces
    }

    /// The lowest and the highest value, or `None` if there are no values.
    #[must_use]
    pub fn range(&self) -> Option<(f64, f64)> {
        self.pieces
            .iter()
            .flatten()
            .map(|(_, value)| (*value, *value))
            .reduce(|(low, high), (value, _)| (low.min(value), high.max(value)))
    }

    /// The average of the values at most this many seconds before or after a time. `None` if there are none.
    #[must_use]
    pub fn around(&self, time: f64, seconds: f64) -> Option<f64> {
        let mut sum = 0.0;
        let mut count = 0.0;
        for piece in &self.pieces {
            let start = piece.partition_point(|(other, _)| *other < time - seconds);
            let near = piece[start..]
                .iter()
                .take_while(|(other, _)| *other <= time + seconds);
            for (_, value) in near {
                sum += value;
                count += 1.0;
            }
        }
        (count > 0.0).then_some(sum / count)
    }

    /// Leaves out values that would make no difference in a chart of this many columns. The lowest and the highest of
    /// each column stay, so that no peak is lost.
    #[must_use]
    pub fn thinned(&self, duration: f64, columns: u32) -> Self {
        if duration <= 0.0 {
            return self.clone();
        }
        let column = |time: f64| (time / duration * f64::from(columns)).floor();
        let thin = |piece: &Vec<(f64, f64)>| {
            piece
                .chunk_by(|(a, _), (b, _)| column(*a).total_cmp(&column(*b)).is_eq())
                .flat_map(|values| {
                    let by_value = |a: &&(f64, f64), b: &&(f64, f64)| a.1.total_cmp(&b.1);
                    let low = values.iter().min_by(by_value).copied();
                    let high = values.iter().max_by(by_value).copied();
                    // In the order they came in, and only once if they are the same.
                    let (first, second) = if low.map(|low| low.0) <= high.map(|high| high.0) {
                        (low, high)
                    } else {
                        (high, low)
                    };
                    first.into_iter().chain(second.filter(|_| first != second))
                })
                .collect()
        };
        Self::new(self.pieces.iter().map(thin).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series() -> Series {
        // Ten values a second for 100 seconds, and one peak.
        let mut piece: Vec<_> = (0..1000)
            .map(|index| (f64::from(index) / 10.0, f64::from(index % 3)))
            .collect();
        piece[555].1 = 50.0;
        Series::new(vec![piece])
    }

    #[test]
    fn thinning_keeps_the_peaks() {
        let thinned = series().thinned(100.0, 20);
        let piece = &thinned.pieces()[0];
        assert_eq!(piece.len(), 40);
        assert!(piece.contains(&(55.5, 50.0)));
        assert!(piece.is_sorted_by_key(|(time, _)| *time));
        assert_eq!(thinned.range(), series().range());
    }

    #[test]
    fn thinning_keeps_a_few_values_as_they_are() {
        let few = Series::new(vec![vec![(0.0, 1.0), (1.0, 2.0)], vec![(5.0, 3.0)]]);
        assert_eq!(few.thinned(6.0, 300), few);
    }

    #[test]
    fn averages_around_a_time() {
        let few = Series::new(vec![vec![(0.0, 1.0), (1.0, 3.0)], vec![(5.0, 9.0)]]);
        assert_eq!(few.around(0.5, 0.5), Some(2.0));
        assert_eq!(few.around(5.2, 0.5), Some(9.0));
        assert_eq!(few.around(3.0, 0.5), None);
    }
}
