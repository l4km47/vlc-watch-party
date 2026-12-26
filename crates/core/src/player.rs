//! What the rest of the app needs from a player, independent of VLC.

use tokio::sync::{mpsc, watch};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayState {
    Loading,
    Playing,
    Paused,
    Stopped,
}

/// One reading from the player. Times are in ms.
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub state: PlayState,
    pub position: f64,
    pub length: f64,
    pub rate: f64,
    pub uri: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Play,
    Pause,
    Seek(f64),
    Rate(f64),
    Quit,
}

/// A running player. When it closes, both channels close.
pub struct Player {
    pub readings: watch::Receiver<Tracked>,
    pub commands: mpsc::Sender<Command>,
}

/// VLC refreshes its clock only every 250 ms or so. This remembers when the
/// position last changed and fills in the time since.
#[derive(Clone, Debug, PartialEq)]
pub struct Tracked {
    pub reading: Reading,
    since: f64,
    raw: f64,
}

/// With no refresh for this long the player is stuck, so stop assuming progress.
const MAX_GAP: f64 = 700.0;

impl Tracked {
    pub fn new(reading: Reading, now: f64) -> Self {
        Self { raw: reading.position, since: now, reading }
    }

    pub fn position(&self, now: f64) -> f64 {
        if self.reading.state != PlayState::Playing {
            return self.reading.position;
        }
        self.reading.position + (now - self.since).clamp(0.0, MAX_GAP) * self.reading.rate
    }

    pub fn update(&mut self, mut reading: Reading, now: f64) {
        if reading.position != self.raw {
            self.raw = reading.position;
            self.since = now;
        } else if reading.state != self.reading.state || reading.rate != self.reading.rate {
            // Same clock value, but it moves differently from here on. VLC does not
            // refresh it when pausing, so count the time up to this moment.
            reading.position = self.position(now);
            self.since = now;
        } else {
            reading.position = self.reading.position;
        }
        self.reading = reading;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(state: PlayState, position: f64, rate: f64) -> Reading {
        Reading { state, position, length: 1e6, rate, uri: String::new() }
    }

    #[test]
    fn fills_in_between_refreshes() {
        use PlayState::*;
        let mut t = Tracked::new(reading(Playing, 1000.0, 1.0), 0.0);
        t.update(reading(Playing, 1000.0, 1.0), 100.0);
        assert_eq!(t.position(200.0), 1200.0);
        t.update(reading(Playing, 1000.0, 2.0), 200.0);
        assert_eq!(t.position(250.0), 1300.0);
        t.update(reading(Playing, 1260.0, 2.0), 250.0);
        assert_eq!(t.position(250.0), 1260.0);
        assert_eq!(t.position(99_999.0), 1260.0 + MAX_GAP * 2.0);
    }

    #[test]
    fn pausing_between_refreshes_keeps_the_time_played() {
        use PlayState::*;
        let mut t = Tracked::new(reading(Playing, 1000.0, 1.0), 0.0);
        t.update(reading(Paused, 1000.0, 1.0), 200.0);
        t.update(reading(Paused, 1000.0, 1.0), 900.0);
        assert_eq!(t.position(5000.0), 1200.0);
    }

    #[test]
    fn a_long_pause_is_not_counted_as_progress() {
        use PlayState::*;
        let mut t = Tracked::new(reading(Paused, 5000.0, 1.0), 0.0);
        assert_eq!(t.position(60_000.0), 5000.0);
        t.update(reading(Playing, 5000.0, 1.0), 60_000.0);
        assert_eq!(t.position(60_100.0), 5100.0);
    }
}
