//! Everything the app does apart from drawing: invites, the room connection,
//! keeping a guest in step with the host, and controlling VLC.

pub mod clock;
pub mod follow;
pub mod invite;
pub mod player;
pub mod protocol;
pub mod session;
pub mod vlc;

use std::sync::LazyLock;
use std::time::Instant;

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Milliseconds on this machine's monotonic clock, which no clock change can move.
pub fn now_ms() -> f64 {
    START.elapsed().as_secs_f64() * 1000.0
}
