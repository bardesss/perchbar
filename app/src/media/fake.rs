//! Players for tests.

use std::sync::Mutex;
use std::time::Instant;

use super::{Command, Done, Media, Session, Status};

type WhenShown = Box<dyn Fn(&[String]) + Send>;

/// Plays what a test tells it, and keeps what it was asked.
#[derive(Default)]
pub struct FakeMedia {
    pub list: Mutex<Vec<Session>>,
    pub listened: Mutex<Vec<bool>>,
    pub sent: Mutex<Vec<(String, Command)>>,
    pub shown: Mutex<Vec<Vec<String>>>,
    pub when_shown: Mutex<Option<WhenShown>>,
}

impl Media for FakeMedia {
    fn listen(&self, on: bool) {
        self.listened.lock().unwrap().push(on);
    }

    fn sessions(&self) -> Vec<Session> {
        self.list.lock().unwrap().clone()
    }

    /// Only a player in the list says yes.
    fn send(&self, id: &str, command: Command) -> Done {
        self.sent.lock().unwrap().push((id.to_string(), command));
        let known = self.list.lock().unwrap().iter().any(|s| s.id == id);
        Box::pin(async move { known })
    }

    fn shown(&self, covers: Vec<String>) {
        if let Some(f) = &*self.when_shown.lock().unwrap() {
            f(&covers);
        }
        self.shown.lock().unwrap().push(covers);
    }
}

/// A player at the start of a song.
pub fn session(id: &str, title: &str) -> Session {
    Session {
        id: id.into(),
        app: id.into(),
        app_name: String::new(),
        title: title.into(),
        artist: String::new(),
        album: String::new(),
        status: Status::Playing,
        position: 0.0,
        at: Instant::now(),
        duration: 200.0,
        can_play_pause: true,
        can_next: true,
        can_previous: true,
        cover: None,
    }
}
