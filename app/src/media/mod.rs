//! What is playing on this PC, for widgets with the `media` permission.
//!
//! Titles, artists, albums and covers are private: nothing in here writes
//! them to the log, and the types that hold them have no `Debug`.

mod changes;
#[cfg(test)]
pub mod fake;
mod windows;

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

pub use changes::Changes;
pub use windows::WindowsMedia;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Playing,
    Paused,
    Stopped,
}

/// One player. No `Debug`: it must not end up in a log.
#[derive(Clone, PartialEq)]
pub struct Session {
    /// Stays the same while the player is open.
    pub id: String,
    /// The app id Windows gives.
    pub app: String,
    /// The name people know; empty when Windows has none.
    pub app_name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub status: Status,
    /// Seconds, at `at`.
    pub position: f64,
    /// When Windows last updated `position`.
    pub at: Instant,
    /// Seconds, 0 when unknown.
    pub duration: f64,
    pub can_play_pause: bool,
    pub can_next: bool,
    pub can_previous: bool,
    /// The id of its cover in `strip::covers`.
    pub cover: Option<String>,
}

impl Session {
    /// The position at `now`: it grows only while playing and stays from 0
    /// to `duration`, when that is known.
    pub fn position_at(&self, now: Instant) -> f64 {
        let played = match self.status {
            Status::Playing => now.saturating_duration_since(self.at).as_secs_f64(),
            Status::Paused | Status::Stopped => 0.0,
        };
        let position = (self.position + played).max(0.0);
        if self.duration > 0.0 {
            position.min(self.duration)
        } else {
            position
        }
    }
}

/// What a widget can ask a player after a click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    PlayPause,
    Next,
    Previous,
}

pub type Done = Pin<Box<dyn Future<Output = bool> + Send>>;

/// How long a player may take to answer a command.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);

/// What is playing. The scheduler and the sandbox only know this trait.
pub trait Media: Send + Sync {
    /// Starts or stops listening. Returns at once.
    fn listen(&self, on: bool);
    /// The last list, the current player first. Never waits. Empty while not
    /// listening and after an error; then it also asks for another try.
    fn sessions(&self) -> Vec<Session>;
    /// Whether the player took the command. False after 2 seconds, for an
    /// unknown player and for a command it does not allow.
    fn send(&self, id: &str, command: Command) -> Done;
    /// The covers that widgets show now. Others are forgotten, except those
    /// of the current list and the last few before it.
    fn shown(&self, covers: Vec<String>);
}

/// No players at all, for tests that are not about them.
pub struct NoMedia;

impl Media for NoMedia {
    fn listen(&self, _on: bool) {}

    fn sessions(&self) -> Vec<Session> {
        Vec::new()
    }

    fn send(&self, _id: &str, _command: Command) -> Done {
        Box::pin(async { false })
    }

    fn shown(&self, _covers: Vec<String>) {}
}
