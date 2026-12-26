//! Estimates the server's clock from ping round trips.

use std::collections::VecDeque;

/// About two minutes of pings, so at least one is likely to have been quick both ways.
const KEEP: usize = 30;

#[derive(Default)]
pub struct ServerClock {
    /// (round trip, offset) of recent pings.
    samples: VecDeque<(f64, f64)>,
}

impl ServerClock {
    /// `sent` and `received` are local times; `server` is the server's time in between.
    pub fn add(&mut self, sent: f64, server: f64, received: f64) {
        let round_trip = received - sent;
        if !(0.0..10_000.0).contains(&round_trip) || !server.is_finite() {
            return;
        }
        if self.samples.len() == KEEP {
            self.samples.pop_front();
        }
        self.samples.push_back((round_trip, server - (sent + received) / 2.0));
    }

    /// Queueing only ever adds delay, so the quickest ping is the most accurate.
    pub fn offset(&self) -> Option<f64> {
        self.samples.iter().min_by(|a, b| a.0.total_cmp(&b.0)).map(|s| s.1)
    }

    pub fn to_server(&self, local: f64) -> Option<f64> {
        Some(local + self.offset()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_is_ignored_in_favour_of_the_quickest_ping() {
        let mut clock = ServerClock::default();
        assert_eq!(clock.offset(), None);
        // True offset 5000. Uneven delays skew every sample except the quick one.
        for (i, (up, down)) in [(20.0, 220.0), (180.0, 25.0), (21.0, 23.0), (300.0, 20.0)].into_iter().enumerate() {
            let sent = i as f64 * 1000.0;
            clock.add(sent, sent + up + 5000.0, sent + up + down);
        }
        assert!((clock.offset().unwrap() - 5000.0).abs() < 2.0);
        clock.add(10.0, 0.0, 5.0);
        clock.add(0.0, f64::NAN, 1.0);
        assert!((clock.offset().unwrap() - 5000.0).abs() < 2.0);
    }
}
