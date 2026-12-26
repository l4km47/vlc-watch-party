//! Decides what a guest's player must do to stay with the host.
//!
//! Pure logic: times go in, commands come out, so it is tested in simulated time.

use std::collections::VecDeque;

use crate::player::{Command, PlayState, Tracked};
use crate::protocol::{Playback, Status};

/// Start correcting beyond this, in ms, and stop once within `CLOSE`.
const DRIFT: f64 = 120.0;
const CLOSE: f64 = 30.0;
/// Too far to catch up unnoticed, so jump.
const JUMP: f64 = 1000.0;
/// Right after starting or jumping, one more jump is barely noticed and settles sooner.
const REAIM: f64 = 300.0;
const MAX_NUDGE: f64 = 0.05;
/// How long the player needs before readings can be trusted again.
const SETTLE_SEEK: f64 = 900.0;
const SETTLE: f64 = 350.0;
const WINDOW: usize = 5;

pub struct Follower {
    quiet_until: f64,
    drifts: VecDeque<f64>,
    correcting: bool,
    /// How far ahead to seek, learned from how late this player lands.
    lead: f64,
    learning: bool,
    /// Playback just started or jumped, so the next correction may be a jump.
    fresh: bool,
    /// The host's speed at the last tick.
    host_rate: Option<f64>,
    /// Last paused target we sought to, so an inexact file is not sought forever.
    parked: Option<(f64, u8)>,
}

impl Default for Follower {
    fn default() -> Self {
        Self { quiet_until: 0.0, drifts: VecDeque::new(), correcting: false, lead: 200.0, learning: false, fresh: false, host_rate: None, parked: None }
    }
}

pub fn target_position(host: &Playback, server_now: f64) -> f64 {
    let elapsed = if host.playing { (server_now - host.at).max(0.0) } else { 0.0 };
    host.position + elapsed * host.rate
}

impl Follower {
    /// Call about ten times a second. `now` is local time, `server_now` the same moment in server time.
    pub fn tick(&mut self, host: &Playback, player: &Tracked, now: f64, server_now: f64) -> (Status, Vec<Command>) {
        let state = player.reading.state;
        if matches!(state, PlayState::Loading | PlayState::Stopped) {
            self.reset();
            // A stopped player with media ready only needs a nudge to load it.
            let start = state == PlayState::Stopped && host.playing && self.wait(now, 2000.0);
            return (Status::Waiting, if start { vec![Command::Play] } else { vec![] });
        }

        let length = player.reading.length;
        let end = if length > 0.0 { (length - 500.0).max(0.0) } else { f64::INFINITY };
        let target = target_position(host, server_now);
        let past_end = target > end;
        let drift = player.position(now) - target.min(end);

        if !host.playing || past_end {
            return self.hold(state, target.min(end), drift, now);
        }
        self.parked = None;

        if state == PlayState::Paused {
            if now < self.quiet_until {
                return (Status::Adjusting, vec![]);
            }
            let mut commands = vec![];
            if drift.abs() > REAIM {
                commands.push(self.seek(target, host.rate, end));
            }
            commands.push(Command::Play);
            self.fresh = true;
            self.wait_for(now, SETTLE_SEEK);
            return (Status::Adjusting, commands);
        }

        // Every moment at the old speed adds drift, so match a new one at once.
        if self.host_rate.replace(host.rate).is_some_and(|old| old != host.rate) {
            self.wait_for(now, SETTLE);
            return (Status::Adjusting, vec![Command::Rate(host.rate)]);
        }
        if now < self.quiet_until {
            return (if self.correcting { Status::Adjusting } else { Status::Synced }, vec![]);
        }
        self.drifts.push_back(drift);
        if self.drifts.len() < WINDOW {
            return (if self.correcting { Status::Adjusting } else { Status::Synced }, vec![]);
        }
        if self.drifts.len() > WINDOW {
            self.drifts.pop_front();
        }
        let mut sorted: Vec<f64> = self.drifts.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        let drift = sorted[WINDOW / 2];

        if self.learning {
            self.learning = false;
            if drift.abs() < 2000.0 {
                self.lead = (self.lead - drift * 0.7).clamp(0.0, 1500.0);
            }
        }

        let fresh = std::mem::take(&mut self.fresh);
        if drift.abs() > if fresh { REAIM } else { JUMP } {
            // Only a real jump earns a second one, so this cannot repeat.
            self.fresh = drift.abs() > JUMP;
            self.correcting = true;
            self.wait_for(now, SETTLE_SEEK);
            let mut commands = vec![self.seek(target, host.rate, end)];
            if (player.reading.rate - host.rate).abs() > 0.004 {
                commands.push(Command::Rate(host.rate));
            }
            return (Status::Adjusting, commands);
        }

        self.correcting = drift.abs() > if self.correcting { CLOSE } else { DRIFT };
        let nudge = if self.correcting { (-drift / 2000.0).clamp(-MAX_NUDGE, MAX_NUDGE) } else { 0.0 };
        // Whole percents, so tiny changes do not cause a stream of commands.
        let mut percent = (nudge * 100.0).round();
        if self.correcting && percent == 0.0 {
            percent = -drift.signum();
        }
        let rate = host.rate * (1.0 + percent / 100.0);
        let status = if self.correcting { Status::Adjusting } else { Status::Synced };
        if (player.reading.rate - rate).abs() > 0.004 {
            self.wait_for(now, SETTLE);
            return (status, vec![Command::Rate(rate)]);
        }
        (status, vec![])
    }

    /// The host is paused: stop at the same frame.
    fn hold(&mut self, state: PlayState, target: f64, drift: f64, now: f64) -> (Status, Vec<Command>) {
        self.drifts.clear();
        self.correcting = false;
        self.learning = false;
        if state == PlayState::Playing {
            // Pausing is urgent, so it does not wait for an earlier command to settle.
            self.parked = None;
            self.quiet_until = now + SETTLE;
            return (Status::Adjusting, vec![Command::Pause]);
        }
        if drift.abs() <= CLOSE {
            return (Status::Synced, vec![]);
        }
        if now < self.quiet_until {
            return (Status::Adjusting, vec![]);
        }
        let tries = match self.parked {
            Some((at, tries)) if at == target => tries,
            _ => 0,
        };
        if tries >= 2 {
            return (Status::Synced, vec![]);
        }
        self.parked = Some((target, tries + 1));
        self.wait_for(now, SETTLE);
        (Status::Adjusting, vec![Command::Seek(target)])
    }

    fn seek(&mut self, target: f64, rate: f64, end: f64) -> Command {
        self.learning = true;
        Command::Seek((target + self.lead * rate).clamp(0.0, end))
    }

    fn wait_for(&mut self, now: f64, ms: f64) {
        self.quiet_until = now + ms;
        self.drifts.clear();
    }

    fn wait(&mut self, now: f64, ms: f64) -> bool {
        let ready = now >= self.quiet_until;
        if ready {
            self.wait_for(now, ms);
        }
        ready
    }

    fn reset(&mut self) {
        self.drifts.clear();
        self.correcting = false;
        self.learning = false;
        self.parked = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::Reading;

    /// A player with VLC's measured habits: a clock refreshed every 250 ms and
    /// 80 to 350 ms of delay after a seek.
    struct Sim {
        now: f64,
        position: f64,
        shown: f64,
        refreshed: f64,
        stalled_until: f64,
        state: PlayState,
        rate: f64,
        /// How fast this machine's playback runs compared to the host's.
        skew: f64,
        seed: u32,
        tracked: Tracked,
        follower: Follower,
        commands: Vec<Command>,
        status: Status,
    }

    impl Sim {
        fn new(position: f64, state: PlayState) -> Self {
            let reading = Reading { state, position, length: 7_200_000.0, rate: 1.0, uri: String::new() };
            Self {
                now: 0.0, position, shown: position, refreshed: 0.0, stalled_until: 0.0, state, rate: 1.0, skew: 1.0, seed: 7,
                tracked: Tracked::new(reading, 0.0), follower: Follower::default(), commands: vec![], status: Status::Waiting,
            }
        }

        fn random(&mut self) -> f64 {
            self.seed = self.seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            f64::from(self.seed >> 8) / f64::from(1u32 << 24)
        }

        fn step(&mut self, host: &Playback, noise: f64) {
            self.now += 10.0;
            if self.state == PlayState::Playing && self.now >= self.stalled_until {
                self.position += 10.0 * self.rate * self.skew;
                if self.now - self.refreshed >= 250.0 {
                    self.shown = self.position;
                    self.refreshed = self.now;
                }
            }
            if self.now % 40.0 == 0.0 {
                let reading = Reading { state: self.state, position: self.shown, rate: self.rate, ..self.tracked.reading.clone() };
                self.tracked.update(reading, self.now);
            }
            if self.now % 100.0 == 0.0 {
                let jitter = (self.random() - 0.5) * noise;
                let (status, commands) = self.follower.tick(host, &self.tracked, self.now, self.now + jitter);
                self.status = status;
                for command in commands {
                    self.apply(command);
                }
            }
        }

        fn apply(&mut self, command: Command) {
            self.commands.push(command);
            match command {
                Command::Play => self.state = PlayState::Playing,
                Command::Pause => self.state = PlayState::Paused,
                Command::Rate(rate) => self.rate = rate,
                Command::Quit => unreachable!("following never closes the player"),
                Command::Seek(to) => {
                    self.position = to;
                    self.shown = to;
                    self.refreshed = self.now;
                    self.stalled_until = self.now + 80.0 + self.random() * 270.0;
                }
            }
        }

        fn run(&mut self, host: &Playback, ms: f64) {
            let end = self.now + ms;
            while self.now < end {
                self.step(host, 40.0);
            }
        }

        fn error(&self, host: &Playback) -> f64 {
            self.position - target_position(host, self.now)
        }

        fn seeks(&self) -> usize {
            self.commands.iter().filter(|c| matches!(c, Command::Seek(_))).count()
        }
    }

    fn playing(position: f64, at: f64) -> Playback {
        Playback { playing: true, position, rate: 1.0, at }
    }

    #[test]
    fn a_late_joiner_catches_up_and_stays() {
        let host = playing(600_000.0, 0.0);
        let mut sim = Sim::new(0.0, PlayState::Paused);
        sim.run(&host, 15_000.0);
        assert!(sim.error(&host).abs() < 150.0, "{}", sim.error(&host));
        let (mut worst, seeks) = (0f64, sim.seeks());
        for _ in 0..600 {
            sim.run(&host, 100.0);
            worst = worst.max(sim.error(&host).abs());
        }
        assert!(worst < 200.0, "{worst}");
        assert!(seeks <= 3 && sim.seeks() == seeks, "no jumps while watching");
        assert_eq!(sim.rate, 1.0);
    }

    #[test]
    fn small_drift_is_fixed_by_speed_alone() {
        for start in [-800.0, -300.0, 300.0, 800.0] {
            let host = playing(10_000.0, 0.0);
            let mut sim = Sim::new(10_000.0 + start, PlayState::Playing);
            sim.run(&host, 30_000.0);
            assert!(sim.error(&host).abs() < 120.0, "{start}: {}", sim.error(&host));
            assert_eq!(sim.seeks(), 0);
            assert!(sim.commands.iter().all(|c| matches!(c, Command::Rate(r) if (0.95..=1.05).contains(r))));
            assert!(sim.commands.len() < 25, "{}", sim.commands.len());
        }
    }

    #[test]
    fn a_slightly_fast_clock_never_builds_up() {
        let host = playing(0.0, 0.0);
        let mut sim = Sim::new(0.0, PlayState::Playing);
        sim.skew = 1.001;
        // Nearly two hours, stopping short of the end of the file.
        for _ in 0..7000 {
            sim.run(&host, 1000.0);
            assert!(sim.error(&host).abs() < 250.0);
        }
        assert_eq!(sim.seeks(), 0);
    }

    #[test]
    fn pause_lands_together_and_undoes_local_play() {
        let mut sim = Sim::new(50_000.0, PlayState::Playing);
        let paused = Playback { playing: false, position: 50_080.0, rate: 1.0, at: 0.0 };
        sim.run(&paused, 3000.0);
        assert_eq!(sim.state, PlayState::Paused);
        assert!((sim.position - 50_080.0).abs() < 80.0, "{}", sim.position);
        assert_eq!(sim.status, Status::Synced);
        sim.apply(Command::Play);
        sim.run(&paused, 3000.0);
        assert_eq!(sim.state, PlayState::Paused);
        assert!((sim.position - 50_080.0).abs() < 80.0, "{}", sim.position);
    }

    #[test]
    fn guest_seeking_or_pausing_is_pulled_back() {
        let host = playing(100_000.0, 0.0);
        let mut sim = Sim::new(100_000.0, PlayState::Playing);
        sim.run(&host, 3000.0);
        sim.apply(Command::Seek(5_000_000.0));
        sim.run(&host, 15_000.0);
        assert!(sim.error(&host).abs() < 150.0);
        sim.apply(Command::Pause);
        sim.run(&host, 15_000.0);
        assert!(sim.error(&host).abs() < 150.0);
        assert_eq!(sim.state, PlayState::Playing);
    }

    #[test]
    fn host_speed_is_followed() {
        let host = Playback { rate: 1.5, ..playing(0.0, 0.0) };
        let mut sim = Sim::new(0.0, PlayState::Playing);
        sim.run(&host, 30_000.0);
        assert!(sim.error(&host).abs() < 200.0);
        assert!((sim.rate - 1.5).abs() < 0.08);
    }

    #[test]
    fn a_shorter_file_stops_at_its_end_without_fighting() {
        let host = playing(7_300_000.0, 0.0);
        let mut sim = Sim::new(7_100_000.0, PlayState::Playing);
        sim.run(&host, 20_000.0);
        assert_eq!(sim.state, PlayState::Paused);
        assert!(sim.commands.len() <= 4, "{:?}", sim.commands);
    }

    #[test]
    fn an_inexact_paused_seek_is_not_repeated_forever() {
        let mut follower = Follower::default();
        let host = Playback { playing: false, position: 5000.0, rate: 1.0, at: 0.0 };
        let reading = Reading { state: PlayState::Paused, position: 4000.0, length: 1e6, rate: 1.0, uri: String::new() };
        let player = Tracked::new(reading, 0.0);
        let sent: usize = (0..200).map(|i| follower.tick(&host, &player, f64::from(i) * 100.0, 0.0).1.len()).sum();
        assert_eq!(sent, 2);
    }
}
