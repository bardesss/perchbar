//! Decides when a change in what is playing needs a run.
//!
//! Windows tells a song change in pieces: the new position and duration come
//! first, the title and the cover up to half a second later. A run in between
//! would show the old title with the bar of the new song.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::Session;

/// Changes within this time give one run.
pub const GATHER: Duration = Duration::from_millis(250);
/// How long a run waits at most for a title or cover that is on its way.
pub const WAIT_FOR_TITLE: Duration = Duration::from_millis(600);
/// A position this far from the expected one means that someone seeked.
pub const SEEK_SECS: f64 = 2.0;

/// What is still on its way for one player.
#[derive(Default)]
struct Expected {
    /// A title event, after the bar of another song.
    event: bool,
    /// A title, for a player that appeared without one.
    title: bool,
    /// A cover, for a new title.
    cover: bool,
}

impl Expected {
    fn any(&self) -> bool {
        self.event || self.title || self.cover
    }
}

/// Decides when what is playing changed enough for a run.
#[derive(Default)]
pub struct Changes {
    /// The players as they last changed, the current one first. Regular
    /// updates are not in here, so small errors in them do not add up.
    known: Vec<Session>,
    /// When the first change came that waits for a run.
    first: Option<Instant>,
    /// By player.
    expected: HashMap<String, Expected>,
    /// When the last thing that was expected came.
    complete: Option<Instant>,
    /// Players whose new title came before the bar that belongs to it.
    early: HashSet<String>,
    /// Each player as it was before the change that is going on.
    settled: HashMap<String, Session>,
}

impl Changes {
    /// The list as Windows gives it now, the current player first. `titled`:
    /// the ids whose title or cover event just came.
    pub fn see(&mut self, sessions: &[Session], titled: &[String], now: Instant) {
        let waited = self.waits();
        let current = |list: &[Session]| list.first().map(|s| s.id.clone());
        let mut changed = current(&self.known) != current(sessions)
            || self.known.len() != sessions.len()
            || sessions.iter().any(|s| self.find(&s.id).is_none());

        let mut known = Vec::with_capacity(sessions.len());
        for new in sessions {
            let has_event = titled.contains(&new.id);
            let old = self.find(&new.id).cloned();
            self.follow(old.as_ref(), new, has_event, now);
            known.push(match old {
                Some(old) if !differs(&old, new, now) => old,
                _ => {
                    changed = true;
                    new.clone()
                }
            });
        }
        self.known = known;
        let known = &self.known;
        self.expected
            .retain(|id, e| e.any() && known.iter().any(|s| &s.id == id));
        self.settled
            .retain(|id, _| sessions.iter().any(|s| &s.id == id));
        for new in sessions {
            if !self.halfway(&new.id) {
                self.settled.insert(new.id.clone(), new.clone());
            }
        }

        if changed && self.first.is_none() {
            self.first = Some(now);
        }
        if waited && !self.waits() {
            self.complete = Some(now);
        }
    }

    /// The list for a run that starts now: a player in the middle of a song
    /// change is as it was before that, so nobody sees a mix of two songs.
    pub fn settled(&self, sessions: &[Session]) -> Vec<Session> {
        let settled = |new: &Session| match self.settled.get(&new.id) {
            Some(old) if self.halfway(&new.id) => old.clone(),
            _ => new.clone(),
        };
        sessions.iter().map(settled).collect()
    }

    /// Whether a part of another song came, and another part not yet.
    fn halfway(&self, id: &str) -> bool {
        self.expected.get(id).is_some_and(Expected::any) || self.early.contains(id)
    }

    /// When a run is due, if anything waits for one.
    pub fn due(&self) -> Option<Instant> {
        let first = self.first?;
        let latest = first + WAIT_FOR_TITLE;
        if self.waits() {
            return Some(latest);
        }
        let gathered = first + GATHER;
        Some(
            self.complete
                .map_or(gathered, |c| c.max(gathered))
                .min(latest),
        )
    }

    /// The run was asked for. What did not come by now is not waited for.
    pub fn done(&mut self) {
        let mut settled = std::mem::take(&mut self.settled);
        settled.retain(|id, _| !self.halfway(id));
        self.settled = settled;
        self.first = None;
        self.expected.clear();
        self.complete = None;
        self.early.clear();
    }

    fn waits(&self) -> bool {
        self.expected.values().any(Expected::any)
    }

    fn find(&self, id: &str) -> Option<&Session> {
        self.known.iter().find(|s| s.id == id)
    }

    /// Keeps track of what is on its way for a player.
    fn follow(&mut self, old: Option<&Session>, new: &Session, has_event: bool, now: Instant) {
        let expected = self.expected.entry(new.id.clone()).or_default();
        if old.is_some_and(|old| starts_over(old, new, now)) {
            expected.event = !self.early.remove(&new.id);
        }
        let retitled = old.is_none_or(|old| other_song(old, new));
        if has_event {
            if expected.event {
                expected.event = false;
            } else if old.is_some() && retitled {
                self.early.insert(new.id.clone());
            }
        }
        expected.title = new.title.is_empty() && (old.is_none() || expected.title);
        expected.cover =
            new.cover.is_none() && !new.title.is_empty() && (retitled || expected.cover);
    }
}

/// Whether the position is not where it was heading.
fn jumped(old: &Session, new: &Session, now: Instant) -> bool {
    (old.position_at(now) - new.position_at(now)).abs() > SEEK_SECS
}

/// Whether this looks like the bar of another song, whose title comes later.
fn starts_over(old: &Session, new: &Session, now: Instant) -> bool {
    old.duration != new.duration || (jumped(old, new, now) && new.position_at(now) < SEEK_SECS)
}

fn other_song(old: &Session, new: &Session) -> bool {
    old.title != new.title || old.artist != new.artist || old.album != new.album
}

/// Whether a widget would show something else for `new` than for `old`.
fn differs(old: &Session, new: &Session, now: Instant) -> bool {
    other_song(old, new)
        || old.status != new.status
        || old.duration != new.duration
        || old.can_play_pause != new.can_play_pause
        || old.can_next != new.can_next
        || old.can_previous != new.can_previous
        || old.cover != new.cover
        || jumped(old, new, now)
}

#[cfg(test)]
mod tests {
    use super::super::Status;
    use super::*;
    use std::slice::from_ref;

    /// A song of 200 s that is 10 s in at `at`.
    fn song(id: &str, title: &str, at: Instant) -> Session {
        Session {
            id: id.into(),
            app: id.into(),
            app_name: String::new(),
            title: title.into(),
            artist: "Artist".into(),
            album: String::new(),
            status: Status::Playing,
            position: 10.0,
            at,
            duration: 200.0,
            can_play_pause: true,
            can_next: true,
            can_previous: true,
            cover: Some(format!("cover of {title}")),
        }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// `Changes` that knows "one" from one player and has nothing to do.
    /// Returns the moment the test starts, ten seconds later.
    fn playing() -> (Changes, Session, Instant) {
        let start = Instant::now();
        let mut c = Changes::default();
        let one = song("a", "one", start);
        c.see(from_ref(&one), &[], start);
        c.done();
        assert_eq!(c.due(), None);
        (c, one, start + Duration::from_secs(10))
    }

    /// What Windows gives first of a song change: the bar of the new song.
    fn restarted(old: &Session, duration: f64, at: Instant) -> Session {
        Session {
            position: 0.0,
            duration,
            at,
            ..old.clone()
        }
    }

    fn renamed(old: &Session, title: &str, cover: Option<&str>) -> Session {
        Session {
            title: title.into(),
            cover: cover.map(str::to_string),
            ..old.clone()
        }
    }

    const A: &str = "a";

    fn a() -> Vec<String> {
        vec![A.to_string()]
    }

    #[test]
    fn position_at_follows_the_clock() {
        let t = Instant::now();
        let later = t + Duration::from_secs(10);
        let s = song(A, "one", t);
        assert_eq!(s.position_at(t), 10.0);
        assert_eq!(s.position_at(later), 20.0);
        for status in [Status::Paused, Status::Stopped] {
            let s = Session {
                status,
                ..s.clone()
            };
            assert_eq!(s.position_at(later), 10.0);
        }
        assert_eq!(s.position_at(t + Duration::from_secs(500)), 200.0);
        let endless = Session {
            duration: 0.0,
            ..s.clone()
        };
        assert_eq!(endless.position_at(t + Duration::from_secs(500)), 510.0);
        let before = Session {
            position: -1.0,
            ..s
        };
        assert_eq!(before.position_at(t), 0.0);
    }

    #[test]
    fn a_song_change_is_one_run_with_the_new_title() {
        let (mut c, one, t) = playing();
        let bar = restarted(&one, 180.0, t);
        c.see(from_ref(&bar), &[], t);
        assert_eq!(c.due(), Some(t + ms(600)));
        let two = renamed(&bar, "two", Some("2"));
        c.see(from_ref(&two), &a(), t + ms(130));
        assert_eq!(c.due(), Some(t + ms(250)));
        // The same events once more, as Spotify sends them.
        c.see(from_ref(&two), &a(), t + ms(131));
        c.see(from_ref(&two), &[], t + ms(140));
        assert_eq!(c.due(), Some(t + ms(250)));
        c.done();
        c.see(&[two], &a(), t + ms(300));
        assert_eq!(c.due(), None);
    }

    #[test]
    fn a_late_title_is_waited_for() {
        let (mut c, one, t) = playing();
        let bar = restarted(&one, 180.0, t);
        c.see(from_ref(&bar), &[], t);
        c.see(&[renamed(&bar, "two", Some("2"))], &a(), t + ms(452));
        assert_eq!(c.due(), Some(t + ms(452)));
    }

    #[test]
    fn a_title_before_its_bar_is_not_waited_for() {
        let (mut c, one, t) = playing();
        let two = renamed(&one, "two", Some("2"));
        c.see(from_ref(&two), &a(), t);
        c.see(&[restarted(&two, 180.0, t)], &[], t + ms(50));
        assert_eq!(c.due(), Some(t + ms(250)));
    }

    /// Someone skips two songs: the title of the first is not the one that
    /// belongs to the bar of the second.
    #[test]
    fn a_second_skip_waits_for_its_own_title() {
        let (mut c, one, t) = playing();
        let bar = restarted(&one, 180.0, t);
        c.see(from_ref(&bar), &[], t);
        let two = renamed(&bar, "two", Some("2"));
        c.see(from_ref(&two), &a(), t + ms(100));
        c.see(from_ref(&two), &a(), t + ms(101));
        let bar = restarted(&two, 150.0, t + ms(200));
        c.see(from_ref(&bar), &[], t + ms(200));
        assert_eq!(c.due(), Some(t + ms(600)));
        c.see(&[renamed(&bar, "three", Some("3"))], &a(), t + ms(330));
        assert_eq!(c.due(), Some(t + ms(330)));
    }

    #[test]
    fn the_same_song_from_the_start_runs_after_600_ms() {
        let (mut c, one, t) = playing();
        c.see(&[restarted(&one, one.duration, t)], &[], t);
        assert_eq!(c.due(), Some(t + ms(600)));
    }

    #[test]
    fn a_player_that_appears_waits_for_its_title_and_cover() {
        let t = Instant::now();
        let mut c = Changes::default();
        c.see(&[], &[], t);
        assert_eq!(c.due(), None);
        let one = song(A, "one", t);
        c.see(&[renamed(&one, "", None)], &[], t);
        assert_eq!(c.due(), Some(t + ms(600)));
        c.see(&[renamed(&one, "one", None)], &a(), t + ms(340));
        assert_eq!(c.due(), Some(t + ms(600)));
        c.see(&[one], &a(), t + ms(350));
        assert_eq!(c.due(), Some(t + ms(350)));
    }

    #[test]
    fn a_player_that_goes_is_not_waited_for() {
        let (mut c, one, t) = playing();
        let other = renamed(&song("b", "", t), "", None);
        c.see(&[one.clone(), other], &[], t);
        assert_eq!(c.due(), Some(t + ms(600)));
        c.see(&[one], &[], t + ms(100));
        assert_eq!(c.due(), Some(t + ms(250)));
        c.done();
        c.see(&[], &[], t + ms(300));
        assert_eq!(c.due(), Some(t + ms(550)));
    }

    #[test]
    fn a_song_without_a_cover_runs_after_600_ms() {
        let (mut c, one, t) = playing();
        let bar = restarted(&one, 180.0, t);
        c.see(from_ref(&bar), &[], t);
        c.see(&[renamed(&bar, "two", None)], &a(), t + ms(130));
        assert_eq!(c.due(), Some(t + ms(600)));
    }

    #[test]
    fn a_pause_runs_after_250_ms() {
        let (mut c, one, t) = playing();
        let paused = Session {
            status: Status::Paused,
            position: 20.0,
            at: t,
            ..one
        };
        c.see(from_ref(&paused), &[], t);
        c.see(from_ref(&paused), &[], t + ms(3));
        c.see(&[paused], &[], t + ms(200));
        assert_eq!(c.due(), Some(t + ms(250)));
    }

    #[test]
    fn other_fields_that_change_run_after_250_ms() {
        let change: [fn(&mut Session); 6] = [
            |s| s.artist = "Other".into(),
            |s| s.album = "Other".into(),
            |s| s.cover = Some("other".into()),
            |s| s.can_play_pause = false,
            |s| s.can_next = false,
            |s| s.can_previous = false,
        ];
        for f in change {
            let (mut c, mut one, t) = playing();
            f(&mut one);
            c.see(&[one], &[], t);
            assert_eq!(c.due(), Some(t + ms(250)));
        }
    }

    #[test]
    fn regular_updates_are_no_change() {
        for status in [Status::Playing, Status::Paused] {
            let start = Instant::now();
            let mut c = Changes::default();
            let one = Session {
                status,
                ..song(A, "one", start)
            };
            c.see(from_ref(&one), &[], start);
            c.done();
            for n in 1..30u32 {
                let now = start + ms(4500) * n;
                let off = if n % 2 == 0 { 1.9 } else { -1.9 };
                let update = Session {
                    position: one.position_at(now) + off,
                    at: now,
                    ..one.clone()
                };
                c.see(&[update], &[], now);
                assert_eq!(c.due(), None, "{status:?} {n}");
            }
        }
    }

    #[test]
    fn a_seek_is_a_change() {
        for status in [Status::Playing, Status::Paused] {
            let start = Instant::now();
            let mut c = Changes::default();
            let one = Session {
                status,
                ..song(A, "one", start)
            };
            c.see(from_ref(&one), &[], start);
            c.done();
            let now = start + Duration::from_secs(5);
            let ahead = Session {
                position: one.position_at(now) + 30.0,
                at: now,
                ..one
            };
            c.see(from_ref(&ahead), &[], now);
            assert_eq!(c.due(), Some(now + ms(250)), "{status:?}");
            // From now on that is where it is.
            c.done();
            c.see(&[ahead], &[], now + ms(4500));
            assert_eq!(c.due(), None, "{status:?}");
        }
    }

    #[test]
    fn another_order_of_the_other_players_is_no_change() {
        let t = Instant::now();
        let mut c = Changes::default();
        let [one, two, three] = ["a", "b", "c"].map(|id| song(id, "one", t));
        c.see(&[one.clone(), two.clone(), three.clone()], &[], t);
        c.done();
        c.see(&[one.clone(), three.clone(), two.clone()], &[], t);
        assert_eq!(c.due(), None);
        c.see(&[two, one, three], &[], t);
        assert_eq!(c.due(), Some(t + ms(250)));
    }

    #[test]
    fn after_done_nothing_is_due() {
        let (mut c, one, t) = playing();
        let bar = restarted(&one, 180.0, t);
        c.see(from_ref(&bar), &[], t);
        c.done();
        assert_eq!(c.due(), None);
        c.see(from_ref(&bar), &[], t + ms(610));
        assert_eq!(c.due(), None);
        // The title comes after all.
        c.see(&[renamed(&bar, "two", Some("2"))], &a(), t + ms(700));
        assert_eq!(c.due(), Some(t + ms(950)));
    }

    #[test]
    fn a_song_with_the_same_title_also_waits_for_its_cover() {
        let (mut c, one, t) = playing();
        let other = Session {
            artist: "Another".into(),
            ..renamed(&one, "one", None)
        };
        c.see(from_ref(&other), &a(), t);
        assert_eq!(c.due(), Some(t + ms(600)));
        let covered = Session {
            cover: Some("cover".into()),
            ..other
        };
        c.see(&[covered], &a(), t + ms(300));
        assert_eq!(c.due(), Some(t + ms(300)));
    }

    /// What a run at this moment gets, as titles and durations.
    fn shown(c: &Changes, list: &[Session]) -> Vec<(String, f64)> {
        let settled = c.settled(list);
        settled.into_iter().map(|s| (s.title, s.duration)).collect()
    }

    fn is(title: &str, duration: f64) -> Vec<(String, f64)> {
        vec![(title.to_string(), duration)]
    }

    #[test]
    fn a_run_in_a_song_change_shows_one_song() {
        let (mut c, one, t) = playing();
        c.see(from_ref(&one), &[], t);
        // The bar comes first, then the title, then the cover.
        let bar = restarted(&one, 180.0, t);
        c.see(from_ref(&bar), &[], t);
        assert_eq!(shown(&c, from_ref(&bar)), is("one", 200.0));
        let titled = renamed(&bar, "two", None);
        c.see(from_ref(&titled), &a(), t + ms(130));
        assert_eq!(shown(&c, from_ref(&titled)), is("one", 200.0));
        let whole = renamed(&bar, "two", Some("cover of two"));
        c.see(from_ref(&whole), &[], t + ms(140));
        assert_eq!(shown(&c, from_ref(&whole)), is("two", 180.0));
    }

    #[test]
    fn a_title_before_its_bar_waits_for_it() {
        let (mut c, one, t) = playing();
        c.see(from_ref(&one), &[], t);
        let titled = renamed(&one, "two", Some("cover of two"));
        c.see(from_ref(&titled), &a(), t);
        assert_eq!(shown(&c, from_ref(&titled)), is("one", 200.0));
        let whole = restarted(&titled, 180.0, t);
        c.see(from_ref(&whole), &[], t + ms(50));
        assert_eq!(shown(&c, from_ref(&whole)), is("two", 180.0));
    }

    #[test]
    fn an_old_song_is_never_shown_after_the_wait() {
        let (mut c, one, t) = playing();
        c.see(from_ref(&one), &[], t);
        // No cover, and no title either in time.
        let bar = restarted(&one, 180.0, t);
        c.see(from_ref(&bar), &[], t);
        c.done();
        assert_eq!(shown(&c, from_ref(&bar)), is("one", 180.0));
        let titled = renamed(&bar, "two", None);
        c.see(from_ref(&titled), &a(), t + ms(700));
        assert_eq!(shown(&c, from_ref(&titled)), is("two", 180.0));
        c.done();
        assert_eq!(shown(&c, from_ref(&titled)), is("two", 180.0));
    }

    #[test]
    fn only_the_player_that_changes_waits() {
        let (mut c, one, t) = playing();
        let other = song("b", "other", t);
        c.see(&[one.clone(), other.clone()], &[], t);
        c.done();
        let bar = restarted(&one, 180.0, t);
        let paused = Session {
            status: Status::Paused,
            ..other
        };
        let list = [paused, bar];
        c.see(&list, &[], t + ms(10));
        let got = c.settled(&list);
        assert!(got[0].id == "b" && got[0].status == Status::Paused);
        assert!(got[1].id == A && got[1].duration == 200.0);
        // It closes, and comes back as if it were new.
        c.see(&list[..1], &[], t + ms(20));
        assert_eq!(c.settled(&list[..1]).len(), 1);
        let new = renamed(&list[1], "", None);
        c.see(from_ref(&new), &[], t + ms(30));
        assert_eq!(shown(&c, from_ref(&new)), is("", 180.0));
    }
}
