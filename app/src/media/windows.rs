//! Windows' media sessions, on a thread of their own.
//!
//! Windows calls the event handlers on threads of its own; they only send a
//! message. The thread itself never waits for a player: what takes time runs
//! next to its loop and sends a message too, so one player that hangs does
//! not hold up the others.
//!
//! Nothing here logs a title, artist, album or cover.

use std::collections::{HashMap, VecDeque};
use std::future::{Future, IntoFuture};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender, WeakUnboundedSender};
use tokio::sync::oneshot;
use windows::core::HSTRING;
use windows::ApplicationModel::AppInfo;
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Player,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackControls as Controls,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};
use windows::Win32::System::Com::CoIncrementMTAUsage;

use super::{Changes, Command, Done, Media, Session, Status, COMMAND_TIMEOUT};
use crate::strip::covers::{Covers, MAX_COVER_BYTES};

/// How long any call to Windows or a player may take.
const TIMEOUT: Duration = Duration::from_secs(2);
/// The waits before a title or cover is read again after a failure.
const RETRIES: [Duration; 3] = [
    Duration::from_millis(200),
    Duration::from_secs(1),
    Duration::from_secs(3),
];
/// Longest title, artist or album passed on. A website chooses its own.
const MAX_TEXT_CHARS: usize = 500;
/// Covers kept after they left the list: a run that started before that still
/// returns them.
const RECENT_COVERS: usize = 4;
/// A list this old is read again when someone asks for it, in case Windows
/// stopped sending events.
const OLD_LIST: Duration = Duration::from_secs(30);
/// Windows counts time in 100 nanoseconds.
const TICKS: i64 = 10_000_000;
/// From 1601, where Windows starts counting, to 1970.
const UNIX_EPOCH_TICKS: i64 = 11_644_473_600 * TICKS;

/// Names a player as long as Perchbar listens to that one.
type Key = u64;

enum Msg {
    Listen(bool),
    /// Windows answered the request to listen with this number.
    Manager(u64, windows::core::Result<Manager>),
    /// Other players, or another current one.
    Players,
    /// Someone asked for the list.
    Asked,
    /// Another position, state or control.
    Moved(Key),
    /// A title event.
    Retitled(Key),
    /// What reading a player's title gave, for the reading with this number.
    Title(Key, u64, Texts),
    Cover(Key, u64, Option<Vec<u8>>),
    Send(String, Command, Instant, oneshot::Sender<bool>),
    Shown(Vec<String>),
}

#[derive(Default)]
struct Shared {
    list: Mutex<Vec<Session>>,
    listening: AtomicBool,
}

impl Shared {
    fn list(&self) -> MutexGuard<'_, Vec<Session>> {
        self.list.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Listens on its own thread. The thread ends when this is dropped; nothing
/// waits for that.
pub struct WindowsMedia {
    shared: Arc<Shared>,
    tx: UnboundedSender<Msg>,
}

impl WindowsMedia {
    /// `changed` runs on the media thread when a run is due.
    pub fn start(covers: Arc<Covers>, changed: impl Fn() + Send + 'static) -> Arc<WindowsMedia> {
        let shared = Arc::new(Shared::default());
        let (tx, rx) = mpsc::unbounded_channel();
        let (weak, theirs) = (tx.downgrade(), shared.clone());
        let spawned = std::thread::Builder::new()
            .name("media".into())
            .spawn(move || run(rx, Listener::new(weak, theirs, covers, Box::new(changed))));
        if let Err(e) = spawned {
            log::warn!("cannot start the media thread: {e}");
        }
        Arc::new(WindowsMedia { shared, tx })
    }

    /// Fails only without the thread, and then nothing is playing.
    fn tell(&self, msg: Msg) {
        let _ = self.tx.send(msg);
    }
}

impl Media for WindowsMedia {
    fn listen(&self, on: bool) {
        self.shared.listening.store(on, Ordering::Release);
        self.tell(Msg::Listen(on));
    }

    fn sessions(&self) -> Vec<Session> {
        if !self.shared.listening.load(Ordering::Acquire) {
            return Vec::new();
        }
        self.tell(Msg::Asked);
        self.shared.list().clone()
    }

    fn send(&self, id: &str, command: Command) -> Done {
        let (reply, answer) = oneshot::channel();
        let until = Instant::now() + COMMAND_TIMEOUT;
        self.tell(Msg::Send(id.to_string(), command, until, reply));
        Box::pin(async move {
            let answer = tokio::time::timeout_at(until.into(), answer).await;
            matches!(answer, Ok(Ok(true)))
        })
    }

    fn shown(&self, covers: Vec<String>) {
        self.tell(Msg::Shown(covers));
    }
}

fn run(mut rx: UnboundedReceiver<Msg>, mut listener: Listener) {
    // COM stays for the whole process. If this thread started and stopped it,
    // it could go while other threads, or a call that is still on its way,
    // use objects of it. SAFETY: no arguments; the cookie is not used.
    if let Err(e) = unsafe { CoIncrementMTAUsage() } {
        log::warn!("media thread: cannot start COM: {e}");
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build();
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(e) => {
            log::warn!("cannot listen to what is playing: {e}");
            return;
        }
    };
    let tasks = tokio::task::LocalSet::new();
    tasks.block_on(&runtime, async {
        loop {
            let due = listener.changes.due();
            let wait = async {
                match due {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                msg = rx.recv() => match msg {
                    Some(msg) => listener.handle(msg),
                    None => break,
                },
                () = wait => listener.run_now(),
            }
        }
        listener.stop();
    });
}

/// `call`, given up after [`TIMEOUT`]. None when it failed.
async fn answer<T>(
    call: windows::core::Result<impl IntoFuture<Output = windows::core::Result<T>>>,
) -> Option<T> {
    let answer = tokio::time::timeout(TIMEOUT, call.ok()?.into_future()).await;
    answer.ok()?.ok()
}

/// What `read` gives, tried again after each of [`RETRIES`].
async fn retried<T>(mut read: impl AsyncFnMut() -> Option<T>) -> Option<T> {
    for wait in RETRIES {
        let read = read().await;
        if read.is_some() {
            return read;
        }
        tokio::time::sleep(wait).await;
    }
    read().await
}

/// What is known about the title of a player.
#[derive(Clone, Default, PartialEq)]
struct Texts {
    title: String,
    artist: String,
    album: String,
}

/// The song of a player, and the readings that it comes from.
#[derive(Clone)]
struct Song {
    texts: Texts,
    cover: Option<String>,
    /// The number of the last reading.
    reading: u64,
    /// That reading, or one before it, was for a title event.
    for_event: bool,
    /// That reading did not give a title and a cover, or not yet.
    unread: bool,
}

impl Default for Song {
    fn default() -> Song {
        Song {
            texts: Texts::default(),
            cover: None,
            reading: 0,
            for_event: false,
            unread: true,
        }
    }
}

impl Song {
    /// Starts a reading and gives its number.
    fn start(&mut self, for_event: bool) -> u64 {
        self.reading += 1;
        self.unread = true;
        // A newer reading also answers the event of one that is not used.
        self.for_event |= for_event;
        self.reading
    }

    /// Whether this answers a title event; None for an older reading.
    fn take_title(&mut self, reading: u64, texts: Texts) -> Option<bool> {
        if reading != self.reading {
            return None;
        }
        if self.texts != texts {
            // It belongs to the song before; the new one comes next.
            self.cover = None;
        }
        self.texts = texts;
        Some(std::mem::take(&mut self.for_event))
    }

    /// `cover`: its id, or None for a song without one. Returns whether it
    /// was used.
    fn take_cover(&mut self, reading: u64, cover: Option<String>) -> bool {
        if reading != self.reading {
            return false;
        }
        self.cover = cover;
        self.unread = false;
        true
    }
}

/// Where a player is in its song, as Windows tells it.
#[derive(Clone, Copy, PartialEq)]
struct Timeline {
    /// Seconds.
    position: f64,
    /// Seconds, 0 when unknown.
    duration: f64,
    /// When `position` was right, in Windows' own count. 0 when missing.
    updated: i64,
}

impl Timeline {
    fn read(player: &Player) -> Option<Timeline> {
        let t = player.GetTimelineProperties().ok()?;
        let secs = |ticks: i64| ticks as f64 / TICKS as f64;
        let start = t.StartTime().ok()?.Duration;
        Some(Timeline {
            position: secs(t.Position().ok()?.Duration.saturating_sub(start)),
            duration: secs(t.EndTime().ok()?.Duration.saturating_sub(start)).max(0.0),
            updated: t.LastUpdatedTime().map_or(0, |at| at.UniversalTime),
        })
    }
}

/// A [`Timeline`] on this PC's own clock.
#[derive(Clone, Copy)]
struct Progress {
    told: Timeline,
    status: Status,
    position: f64,
    at: Instant,
}

impl Progress {
    fn new(told: Timeline, status: Status, now: Instant, now_utc: i64) -> Progress {
        let age = match now_utc.saturating_sub(told.updated) {
            age if told.updated > 0 && age > 0 => age,
            _ => 0,
        };
        let age = Duration::from_nanos((age as u64).saturating_mul(100));
        Progress {
            told,
            status,
            position: told.position,
            at: now.checked_sub(age).unwrap_or(now),
        }
    }

    /// What follows when Windows now tells `told` and `status`. A new state
    /// with the old position goes on from where the player was by now.
    fn follow(self, told: Timeline, status: Status, now: Instant, now_utc: i64) -> Progress {
        if told != self.told {
            return Progress::new(told, status, now, now_utc);
        }
        if status == self.status {
            return self;
        }
        let played = match self.status {
            Status::Playing => now.saturating_duration_since(self.at).as_secs_f64(),
            Status::Paused | Status::Stopped => 0.0,
        };
        Progress {
            told,
            status,
            position: self.position + played,
            at: now,
        }
    }
}

fn now_utc() -> i64 {
    let unix = SystemTime::now().duration_since(UNIX_EPOCH);
    let ticks = unix.map_or(0, |d| (d.as_nanos() / 100) as i64);
    ticks.saturating_add(UNIX_EPOCH_TICKS)
}

/// The state of a player; while it changes, the one from before.
fn status(raw: PlaybackStatus, last: Status) -> Status {
    match raw {
        PlaybackStatus::Playing => Status::Playing,
        PlaybackStatus::Paused => Status::Paused,
        PlaybackStatus::Changing => last,
        _ => Status::Stopped,
    }
}

/// For each player in `new` the place in `old` where it was, given the app id
/// and the object of each. An object that is not in `old` takes the place of
/// one of the same app that is gone: Windows can give a player another object.
fn known_players<P: PartialEq>(new: &[(String, P)], old: &[(String, P)]) -> Vec<Option<usize>> {
    let mut found: Vec<Option<usize>> = new
        .iter()
        .map(|(_, object)| old.iter().position(|(_, o)| o == object))
        .collect();
    for (i, (app, _)) in new.iter().enumerate() {
        if found[i].is_none() {
            found[i] = (0..old.len()).find(|n| old[*n].0 == *app && !found.contains(&Some(*n)));
        }
    }
    found
}

/// An id for each player: the one it had, or else its app id, with a number
/// when another player has that.
fn ids(apps: &[String], known: &[Option<String>]) -> Vec<String> {
    let mut taken: Vec<String> = known.iter().flatten().cloned().collect();
    let mut free = |app: &String| {
        let numbered = (2..).map(|n| format!("{app}#{n}"));
        let id = std::iter::once(app.clone())
            .chain(numbered)
            .find(|id| !taken.contains(id))
            .unwrap_or_default();
        taken.push(id.clone());
        id
    };
    let ids = apps.iter().zip(known);
    ids.map(|(app, known)| known.clone().unwrap_or_else(|| free(app)))
        .collect()
}

/// Which of `players` is `current`, given the app id of each and what it
/// tells about its song. `before`: which one it was. That one stays when they
/// tell the same, and when none tells what `current` does.
fn current_player<A: PartialEq, T: PartialEq>(
    current: &(A, T),
    players: &[(A, T)],
    before: Option<usize>,
) -> Option<usize> {
    let pick = |fits: &dyn Fn(&(A, T)) -> bool| {
        let fits = |i: &usize| players.get(*i).is_some_and(fits);
        before
            .filter(fits)
            .or_else(|| (0..players.len()).find(fits))
    };
    pick(&|p| p == current).or_else(|| pick(&|p| p.0 == current.0))
}

fn cover_id(bytes: &[u8]) -> String {
    let hash = |salt: u8| {
        let mut h = DefaultHasher::new();
        (salt, bytes).hash(&mut h);
        h.finish()
    };
    format!("cover-{:016x}{:016x}", hash(0), hash(1))
}

fn cut(text: String) -> String {
    match text.char_indices().nth(MAX_TEXT_CHARS) {
        Some((end, _)) => text[..end].to_string(),
        None => text,
    }
}

/// The name people know an app by; empty when Windows has none.
fn app_name(app: &str) -> String {
    AppInfo::GetFromAppUserModelId(&HSTRING::from(app))
        .and_then(|info| info.DisplayInfo()?.DisplayName())
        .map(|name| cut(name.to_string_lossy()))
        .unwrap_or_default()
}

/// Which covers must stay in the store.
#[derive(Default)]
struct Kept {
    /// On the taskbar.
    shown: Vec<String>,
    /// In the list.
    listed: Vec<String>,
    /// In the lists before that, the oldest first.
    recent: VecDeque<String>,
}

impl Kept {
    fn listed(&mut self, covers: Vec<String>) {
        for old in std::mem::replace(&mut self.listed, covers) {
            if !self.listed.contains(&old) && !self.recent.contains(&old) {
                self.recent.push_back(old);
            }
        }
        while self.recent.len() > RECENT_COVERS {
            self.recent.pop_front();
        }
    }

    fn ids(&self) -> Vec<String> {
        let all = self.shown.iter().chain(&self.listed).chain(&self.recent);
        all.cloned().collect()
    }
}

/// A player and its event handlers, which go when this is dropped.
struct Heard {
    key: Key,
    player: Player,
    tokens: [Option<i64>; 3],
    id: String,
    app: String,
    app_name: String,
    song: Song,
    progress: Progress,
    can_play_pause: bool,
    can_next: bool,
    can_previous: bool,
}

impl Drop for Heard {
    fn drop(&mut self) {
        let [moved, played, retitled] = self.tokens;
        // Fails when the player is gone, and then so are its handlers.
        let _ = moved.map(|t| self.player.RemoveTimelinePropertiesChanged(t));
        let _ = played.map(|t| self.player.RemovePlaybackInfoChanged(t));
        let _ = retitled.map(|t| self.player.RemoveMediaPropertiesChanged(t));
    }
}

impl Heard {
    /// Reads the position, state and controls again.
    fn update(&mut self) {
        let (now, now_utc) = (Instant::now(), now_utc());
        let mut state = self.progress.status;
        if let Ok(info) = self.player.GetPlaybackInfo() {
            state = info
                .PlaybackStatus()
                .map_or(state, |raw| status(raw, state));
            if let Ok(c) = info.Controls() {
                self.can_play_pause = play_pause(&c, state).is_some();
                self.can_next = c.IsNextEnabled().unwrap_or(false);
                self.can_previous = c.IsPreviousEnabled().unwrap_or(false);
            }
        }
        let told = Timeline::read(&self.player).unwrap_or(self.progress.told);
        self.progress = self.progress.follow(told, state, now, now_utc);
    }

    fn session(&self) -> Session {
        Session {
            id: self.id.clone(),
            app: self.app.clone(),
            app_name: self.app_name.clone(),
            title: self.song.texts.title.clone(),
            artist: self.song.texts.artist.clone(),
            album: self.song.texts.album.clone(),
            status: self.progress.status,
            position: self.progress.position,
            at: self.progress.at,
            duration: self.progress.told.duration,
            can_play_pause: self.can_play_pause,
            can_next: self.can_next,
            can_previous: self.can_previous,
            cover: self.song.cover.clone(),
        }
    }
}

enum PlayPause {
    Toggle,
    Play,
    Pause,
}

/// How to play or pause a player, if it allows any way to.
fn play_pause(controls: &Controls, state: Status) -> Option<PlayPause> {
    let allowed = |a: windows::core::Result<bool>| a.unwrap_or(false);
    if allowed(controls.IsPlayPauseToggleEnabled()) {
        return Some(PlayPause::Toggle);
    }
    match state {
        Status::Playing => allowed(controls.IsPauseEnabled()).then_some(PlayPause::Pause),
        _ => allowed(controls.IsPlayEnabled()).then_some(PlayPause::Play),
    }
}

/// The manager and its event handlers, which go when this is dropped.
struct Managed {
    manager: Manager,
    tokens: [Option<i64>; 2],
}

impl Drop for Managed {
    fn drop(&mut self) {
        let [players, current] = self.tokens;
        let _ = players.map(|t| self.manager.RemoveSessionsChanged(t));
        let _ = current.map(|t| self.manager.RemoveCurrentSessionChanged(t));
    }
}

/// What the media thread knows.
struct Listener {
    /// Weak: the thread ends when `WindowsMedia` is dropped.
    tx: WeakUnboundedSender<Msg>,
    shared: Arc<Shared>,
    covers: Arc<Covers>,
    changed: Box<dyn Fn() + Send>,
    changes: Changes,
    on: bool,
    /// Numbers each request for a manager; an older answer is not used.
    request: u64,
    /// A request is on its way.
    requested: bool,
    managed: Option<Managed>,
    /// In the order of Windows' list.
    players: Vec<Heard>,
    /// The key of the player that Windows considers current.
    current: Option<Key>,
    last_key: Key,
    read_at: Instant,
    names: HashMap<String, String>,
    kept: Kept,
    /// The log has a warning about the errors that go on now.
    warned: bool,
}

impl Listener {
    fn new(
        tx: WeakUnboundedSender<Msg>,
        shared: Arc<Shared>,
        covers: Arc<Covers>,
        changed: Box<dyn Fn() + Send>,
    ) -> Listener {
        Listener {
            tx,
            shared,
            covers,
            changed,
            changes: Changes::default(),
            on: false,
            request: 0,
            requested: false,
            managed: None,
            players: Vec::new(),
            current: None,
            last_key: 0,
            read_at: Instant::now(),
            names: HashMap::new(),
            kept: Kept::default(),
            warned: false,
        }
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Listen(true) if !self.on => {
                log::debug!("listening to what is playing");
                self.on = true;
                self.request();
            }
            Msg::Listen(false) if self.on => self.stop(),
            Msg::Listen(_) => {}
            Msg::Manager(request, manager) if request == self.request => {
                self.requested = false;
                match manager.and_then(|m| self.manage(m)) {
                    Ok(()) => self.read_players(false),
                    Err(e) => self.failed(&e),
                }
            }
            Msg::Manager(..) => {}
            Msg::Players => self.read_players(false),
            Msg::Asked => {
                if self.managed.is_none() {
                    self.request();
                } else if self.read_at.elapsed() > OLD_LIST {
                    self.read_players(true);
                }
            }
            Msg::Moved(key) => {
                if let Some(p) = self.player(key) {
                    p.update();
                    let app = p.app.clone();
                    if self.players.iter().filter(|p| p.app == app).count() > 1 {
                        // They can be told apart better now.
                        self.find_current();
                    }
                    self.publish(&[]);
                }
            }
            Msg::Retitled(key) => self.read_title(key, true),
            Msg::Title(key, reading, texts) => self.take_title(key, reading, texts),
            Msg::Cover(key, reading, bytes) => self.take_cover(key, reading, bytes),
            Msg::Send(id, command, until, reply) => self.send(&id, command, until, reply),
            Msg::Shown(covers) => {
                self.kept.shown = covers;
                self.covers.keep(&self.kept.ids());
            }
        }
    }

    fn player(&mut self, key: Key) -> Option<&mut Heard> {
        self.players.iter_mut().find(|p| p.key == key)
    }

    /// Runs `work` next to the loop, which gets its answer as a message.
    fn spawn(&self, work: impl Future<Output = Msg> + 'static) {
        let tx = self.tx.clone();
        tokio::task::spawn_local(async move {
            let msg = work.await;
            if let Some(tx) = tx.upgrade() {
                let _ = tx.send(msg);
            }
        });
    }

    /// An event handler that sends what `msg` gives.
    fn handler<S, A>(&self, msg: impl Fn() -> Msg + Send + 'static) -> TypedEventHandler<S, A>
    where
        S: windows::core::RuntimeType + 'static,
        A: windows::core::RuntimeType + 'static,
    {
        let tx = self.tx.clone();
        TypedEventHandler::new(move |_, _| {
            if let Some(tx) = tx.upgrade() {
                let _ = tx.send(msg());
            }
            Ok(())
        })
    }

    /// Asks Windows for its media sessions, unless that is going on.
    fn request(&mut self) {
        if !self.on || self.requested {
            return;
        }
        self.requested = true;
        self.request += 1;
        let request = self.request;
        self.spawn(async move {
            let manager = async { Manager::RequestAsync()?.await };
            let late = windows::Win32::Foundation::ERROR_TIMEOUT;
            let answer = tokio::time::timeout(TIMEOUT, manager).await;
            Msg::Manager(request, answer.unwrap_or_else(|_| Err(late.into())))
        });
    }

    fn manage(&mut self, manager: Manager) -> windows::core::Result<()> {
        // Dropped with its handlers when the second one fails.
        let mut managed = Managed {
            manager,
            tokens: [None; 2],
        };
        let m = &managed.manager;
        managed.tokens[0] = Some(m.SessionsChanged(&self.handler(|| Msg::Players))?);
        let m = &managed.manager;
        managed.tokens[1] = Some(m.CurrentSessionChanged(&self.handler(|| Msg::Players))?);
        self.managed = Some(managed);
        Ok(())
    }

    /// Nothing is playing as far as anyone can tell, until the next try.
    fn failed(&mut self, e: &windows::core::Error) {
        if !std::mem::replace(&mut self.warned, true) {
            // Only the number: Windows' text could name something.
            log::warn!("cannot ask Windows what is playing: {}", e.code());
        }
        self.managed = None;
        self.players.clear();
        self.publish(&[]);
    }

    /// Stops listening and forgets everything about the players.
    fn stop(&mut self) {
        if self.on {
            log::debug!("no longer listening to what is playing");
        }
        self.on = false;
        // An answer that is still on its way is not used.
        self.request += 1;
        self.requested = false;
        self.managed = None;
        self.players.clear();
        self.current = None;
        self.names.clear();
        self.changes = Changes::default();
        self.shared.list().clear();
        self.kept.listed.clear();
        self.kept.recent.clear();
        self.covers.keep(&self.kept.ids());
    }

    /// Reads the list of players again, with the titles that are not known, or
    /// with `all` of them.
    fn read_players(&mut self, all: bool) {
        let Some(managed) = &self.managed else {
            return;
        };
        self.read_at = Instant::now();
        let list = managed.manager.GetSessions();
        let list: Vec<Player> = match list {
            Ok(list) => list.into_iter().collect(),
            Err(e) => return self.failed(&e),
        };
        self.warned = false;
        // One without an app id is closing.
        let named = |p: Player| Some((p.SourceAppUserModelId().ok()?.to_string_lossy(), p));
        let (apps, list): (Vec<String>, Vec<Player>) = list.into_iter().filter_map(named).unzip();

        let old = std::mem::take(&mut self.players);
        let mut old: Vec<Option<Heard>> = old.into_iter().map(Some).collect();
        let was = old.iter().flatten();
        let was: Vec<_> = was.map(|p| (p.app.clone(), p.player.clone())).collect();
        let now: Vec<_> = apps.iter().cloned().zip(list).collect();
        let known = known_players(&now, &was);
        let known: Vec<_> = known.iter().map(|i| old[(*i)?].take()).collect();
        let known_ids: Vec<_> = known.iter().map(|k| Some(k.as_ref()?.id.clone())).collect();
        let ids = ids(&apps, &known_ids);
        let mut unread = Vec::new();
        for (((app, player), id), known) in now.into_iter().zip(ids).zip(known) {
            let heard = match known {
                Some(mut known) if known.player == player => {
                    known.update();
                    if all || known.song.unread {
                        unread.push(known.key);
                    }
                    known
                }
                known => {
                    let mut heard = self.hear(player, id, app);
                    if let Some(known) = known {
                        // What was known stays until its title is read.
                        heard.song = known.song.clone();
                    }
                    unread.push(heard.key);
                    heard
                }
            };
            self.players.push(heard);
        }
        self.find_current();
        for key in unread {
            self.read_title(key, false);
        }
        self.publish(&[]);
    }

    /// Finds the player in the list that Windows considers current. It comes
    /// as another object, so what it tells is compared.
    fn find_current(&mut self) {
        // An error when there is none, which cannot be told apart.
        let current = self.managed.as_ref();
        let current = current.and_then(|m| m.manager.GetCurrentSession().ok());
        let before = self.players.iter();
        let before = before.clone().position(|p| Some(p.key) == self.current);
        self.current = current.and_then(|c| {
            let app = c.SourceAppUserModelId().ok()?.to_string_lossy();
            let told = |p: &Player| {
                let state = p.GetPlaybackInfo().and_then(|i| i.PlaybackStatus());
                (state.ok(), Timeline::read(p))
            };
            let players = self.players.iter();
            let players: Vec<_> = players.map(|p| (&p.app, told(&p.player))).collect();
            let found = current_player(&(&app, told(&c)), &players, before)?;
            Some(self.players[found].key)
        });
    }

    /// Starts to listen to a player.
    fn hear(&mut self, player: Player, id: String, app: String) -> Heard {
        self.last_key += 1;
        let key = self.last_key;
        let tokens = [
            player.TimelinePropertiesChanged(&self.handler(move || Msg::Moved(key))),
            player.PlaybackInfoChanged(&self.handler(move || Msg::Moved(key))),
            player.MediaPropertiesChanged(&self.handler(move || Msg::Retitled(key))),
        ];
        let name = self.names.entry(app.clone());
        let app_name = name.or_insert_with(|| app_name(&app)).clone();
        let state = player.GetPlaybackInfo().and_then(|i| i.PlaybackStatus());
        let state = state.map_or(Status::Stopped, |raw| status(raw, Status::Stopped));
        let told = Timeline::read(&player).unwrap_or(Timeline {
            position: 0.0,
            duration: 0.0,
            updated: 0,
        });
        let mut heard = Heard {
            key,
            player,
            tokens: tokens.map(Result::ok),
            id,
            app,
            app_name,
            song: Song::default(),
            progress: Progress::new(told, state, Instant::now(), now_utc()),
            can_play_pause: false,
            can_next: false,
            can_previous: false,
        };
        heard.update();
        heard
    }

    /// Reads the title and then the cover of a player, next to the loop.
    fn read_title(&mut self, key: Key, for_event: bool) {
        let Some(p) = self.player(key) else {
            return;
        };
        let (reading, player) = (p.song.start(for_event), p.player.clone());
        let tx = self.tx.clone();
        tokio::task::spawn_local(async move {
            // Without an answer the title stays unread, for the next time that
            // the list is read.
            let read = retried(async || answer(player.TryGetMediaPropertiesAsync()).await);
            let Some(read) = read.await else {
                return;
            };
            let text = |t: windows::core::Result<HSTRING>| {
                cut(t.map(|t| t.to_string_lossy()).unwrap_or_default())
            };
            let texts = Texts {
                title: text(read.Title()),
                artist: text(read.Artist()),
                album: text(read.AlbumTitle()),
            };
            let tell = |msg| tx.upgrade().is_some_and(|tx| tx.send(msg).is_ok());
            if tell(Msg::Title(key, reading, texts)) {
                let cover = match read.Thumbnail() {
                    Ok(thumbnail) => retried(async || read_cover(&thumbnail).await).await,
                    Err(_) => Some(None),
                };
                if let Some(cover) = cover {
                    tell(Msg::Cover(key, reading, cover));
                }
            }
        });
    }

    fn take_title(&mut self, key: Key, reading: u64, texts: Texts) {
        let Some(p) = self.player(key) else {
            return;
        };
        let Some(for_event) = p.song.take_title(reading, texts) else {
            return;
        };
        let event = for_event.then(|| p.id.clone());
        self.publish(event.as_slice());
    }

    fn take_cover(&mut self, key: Key, reading: u64, bytes: Option<Vec<u8>>) {
        let id = bytes.as_deref().map(cover_id);
        let covers = self.covers.clone();
        let Some(p) = self.player(key) else {
            return;
        };
        if !p.song.take_cover(reading, id.clone()) {
            return;
        }
        if let (Some(id), Some(bytes)) = (id, bytes) {
            // Before the list with its id can be seen.
            covers.put(&id, bytes);
        }
        self.publish(&[]);
    }

    /// Looks at what changed and passes the list on. `titled`: the ids whose
    /// title event was answered.
    fn publish(&mut self, titled: &[String]) {
        let list = self.sessions();
        self.take_list(&list, titled);
    }

    fn take_list(&mut self, list: &[Session], titled: &[String]) {
        self.changes.see(list, titled, Instant::now());
        self.share(list);
    }

    /// The players, the current one first.
    fn sessions(&self) -> Vec<Session> {
        let mut list: Vec<Session> = self.players.iter().map(Heard::session).collect();
        let first = self
            .players
            .iter()
            .position(|p| Some(p.key) == self.current);
        if let Some(first) = first {
            list[..=first].rotate_right(1);
        }
        list
    }

    /// Gives widgets the list, and keeps its covers.
    fn share(&mut self, list: &[Session]) {
        let settled = self.changes.settled(list);
        // Also those of a song that is not shown yet.
        let covers = settled.iter().chain(list).filter_map(|s| s.cover.clone());
        self.kept.listed(covers.collect());
        *self.shared.list() = settled;
        self.covers.keep(&self.kept.ids());
    }

    /// A run is due.
    fn run_now(&mut self) {
        let list = self.sessions();
        self.run_with(&list);
    }

    fn run_with(&mut self, list: &[Session]) {
        self.changes.done();
        self.share(list);
        (self.changed)();
    }

    /// Passes a command on. `reply` gets nothing when that fails, which
    /// counts as no.
    fn send(&mut self, id: &str, command: Command, until: Instant, reply: oneshot::Sender<bool>) {
        // Whoever clicked gave up: a song skipped by now would be a surprise.
        if Instant::now() >= until {
            return;
        }
        let Some(p) = self.players.iter_mut().find(|p| p.id == id) else {
            return;
        };
        let asked = p.player.GetPlaybackInfo().and_then(|info| {
            let state = info.PlaybackStatus()?;
            let state = status(state, p.progress.status);
            let controls = info.Controls()?;
            Ok(match command {
                Command::PlayPause => match play_pause(&controls, state) {
                    Some(PlayPause::Toggle) => Some(p.player.TryTogglePlayPauseAsync()?),
                    Some(PlayPause::Play) => Some(p.player.TryPlayAsync()?),
                    Some(PlayPause::Pause) => Some(p.player.TryPauseAsync()?),
                    None => None,
                },
                Command::Next if controls.IsNextEnabled()? => Some(p.player.TrySkipNextAsync()?),
                Command::Previous if controls.IsPreviousEnabled()? => {
                    Some(p.player.TrySkipPreviousAsync()?)
                }
                Command::Next | Command::Previous => None,
            })
        });
        if let Ok(Some(asked)) = asked {
            tokio::task::spawn_local(async move {
                let _ = reply.send(answer(Ok(asked)).await == Some(true));
            });
        }
    }
}

/// The bytes of a cover. `Some(None)` for one that is empty or too large,
/// None when it could not be read.
async fn read_cover(thumbnail: &IRandomAccessStreamReference) -> Option<Option<Vec<u8>>> {
    let stream = answer(thumbnail.OpenReadAsync()).await?;
    let size = usize::try_from(stream.Size().ok()?).ok()?;
    if size == 0 || size > MAX_COVER_BYTES {
        return Some(None);
    }
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
    let read = answer(reader.LoadAsync(size as u32)).await?;
    let mut bytes = vec![0; read as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    Some(Some(bytes))
}

#[cfg(test)]
mod tests {
    use super::super::fake::session;
    use super::*;
    use std::slice::from_ref;

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// The ids after Windows' list went from `old` to `new`. A player is its
    /// app id and a number that stands for its object.
    fn next_ids(old: &[(&str, &str, u8)], new: &[(&str, u8)]) -> Vec<String> {
        let own = |(app, n): (&str, u8)| (app.to_string(), n);
        let known: Vec<_> = old.iter().map(|(_, app, n)| own((app, *n))).collect();
        let new: Vec<_> = new.iter().copied().map(own).collect();
        let was = known_players(&new, &known);
        let old_ids = was.iter().map(|w| w.map(|i| old[i].0.to_string()));
        let apps = strings(&new.iter().map(|(app, _)| app.as_str()).collect::<Vec<_>>());
        ids(&apps, &old_ids.collect::<Vec<_>>())
    }

    #[test]
    fn ids_stay_the_same() {
        assert_eq!(next_ids(&[], &[]), strings(&[]));
        let many = [("c", 1), ("a", 2), ("b", 3), ("a", 4), ("a", 5)];
        let want = strings(&["c", "a", "b", "a#2", "a#3"]);
        assert_eq!(next_ids(&[], &many), want);
        let two = [("a", "a", 1), ("a#2", "a", 2)];
        // The first one closes, they change places, or a third one comes.
        assert_eq!(next_ids(&two, &[("a", 2)]), strings(&["a#2"]));
        assert_eq!(
            next_ids(&two, &[("a", 2), ("a", 1)]),
            strings(&["a#2", "a"])
        );
        let three = [("a", 3), ("a", 1), ("a", 2)];
        assert_eq!(next_ids(&two, &three), strings(&["a#3", "a", "a#2"]));
        let one_left = [("a#2", "a", 2)];
        let and_new = [("a", 2), ("a", 3)];
        assert_eq!(next_ids(&one_left, &and_new), strings(&["a#2", "a"]));
        // Windows gives the same player as another object.
        assert_eq!(
            next_ids(&two, &[("a", 7), ("a", 2)]),
            strings(&["a", "a#2"])
        );
        assert_eq!(next_ids(&two, &[("b", 7)]), strings(&["b"]));
    }

    #[test]
    fn the_current_one_of_two_players_of_an_app_is_found() {
        let other = ("b", 9);
        let find = |now: u8, players: &[(&'static str, u8)], before| {
            current_player(&("a", now), players, before)
        };
        assert_eq!(find(1, &[other, ("a", 1), ("a", 2)], None), Some(1));
        assert_eq!(find(2, &[other, ("a", 1), ("a", 2)], None), Some(2));
        assert_eq!(find(2, &[other, ("a", 1), ("a", 2)], Some(1)), Some(2));
        // They tell the same: it stays as it was, or else the first one.
        assert_eq!(find(1, &[("a", 1), other, ("a", 1)], Some(2)), Some(2));
        assert_eq!(find(1, &[("a", 1), other, ("a", 1)], Some(1)), Some(0));
        assert_eq!(find(1, &[("a", 3), ("a", 1), ("a", 1)], Some(0)), Some(1));
        // It moved on between two questions.
        assert_eq!(find(7, &[other, ("a", 1), ("a", 2)], Some(2)), Some(2));
        assert_eq!(find(7, &[other, ("a", 1), ("a", 2)], None), Some(1));
        assert_eq!(find(9, &[other, ("a", 1)], Some(0)), Some(1));
        assert_eq!(find(9, &[other], Some(0)), None);
    }

    #[test]
    fn a_run_during_a_song_change_gets_the_song_before() {
        let covers = Covers::new(Arc::new(|| {}));
        let (tx, _rx) = mpsc::unbounded_channel();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ran = runs.clone();
        let changed = Box::new(move || {
            ran.fetch_add(1, Ordering::Relaxed);
        });
        let mut l = Listener::new(tx.downgrade(), Arc::default(), covers.clone(), changed);
        let one = Session {
            cover: Some("cover 1".into()),
            ..session("a", "one")
        };
        covers.put("cover 1", vec![1]);
        l.take_list(from_ref(&one), &[]);
        l.run_with(from_ref(&one));

        let bar = Session {
            duration: 100.0,
            ..one.clone()
        };
        l.take_list(from_ref(&bar), &[]);
        assert!(l.shared.list()[0].duration == 200.0, "the bar of song one");
        let two = Session {
            title: "two".into(),
            cover: Some("cover 2".into()),
            ..bar.clone()
        };
        let uncovered = Session {
            cover: None,
            ..two.clone()
        };
        l.take_list(from_ref(&uncovered), &["a".to_string()]);
        assert!(*l.shared.list() == [one.clone()], "without its cover");
        assert!(covers.has("cover 1"));
        covers.put("cover 2", vec![1]);
        l.take_list(from_ref(&two), &[]);
        assert!(*l.shared.list() == [two.clone()], "complete");
        assert!(covers.has("cover 2"));

        // When the cover never comes, the run that is due has what there is.
        let runs_before = runs.load(Ordering::Relaxed);
        l.run_with(from_ref(&two));
        let three = Session {
            title: "three".into(),
            cover: None,
            ..one
        };
        l.take_list(from_ref(&three), &["a".to_string()]);
        assert!(*l.shared.list() == [two]);
        l.run_with(from_ref(&three));
        assert!(*l.shared.list() == [three]);
        assert_eq!(runs.load(Ordering::Relaxed), runs_before + 2);
        // A player that closes is gone at once.
        l.take_list(&[], &[]);
        assert!(l.shared.list().is_empty());
    }

    fn texts(title: &str, artist: &str) -> Texts {
        Texts {
            title: title.into(),
            artist: artist.into(),
            album: String::new(),
        }
    }

    #[test]
    fn a_title_that_could_not_be_read_is_read_again() {
        let mut song = Song::default();
        assert!(song.unread, "a new player");
        let first = song.start(false);
        assert_eq!(song.take_title(first, texts("one", "x")), Some(false));
        assert!(song.take_cover(first, Some("cover 1".into())));
        assert!(!song.unread);
        // An event, and then nothing comes of it.
        let failed = song.start(true);
        assert!(song.unread);
        // The next reading answers that event too, and only the last counts.
        let again = song.start(false);
        assert_eq!(song.take_title(failed, texts("old", "x")), None);
        assert_eq!(song.take_title(again, texts("two", "x")), Some(true));
        assert!(!song.take_cover(failed, None));
        assert!(song.unread, "its cover did not come yet");
        assert!(song.take_cover(again, None));
        assert!(!song.unread);
    }

    #[test]
    fn a_cover_goes_with_its_song() {
        let mut song = Song::default();
        let n = song.start(true);
        song.take_title(n, texts("Intro", "one"));
        song.take_cover(n, Some("cover 1".into()));
        // The same song again: its cover stays, also when it cannot be read.
        let n = song.start(true);
        song.take_title(n, texts("Intro", "one"));
        assert_eq!(song.cover.as_deref(), Some("cover 1"));
        let n = song.start(true);
        song.take_title(n, texts("Intro", "two"));
        assert_eq!(song.cover, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_reading_that_fails_is_tried_a_few_times() {
        let begin = tokio::time::Instant::now();
        let mut tries = 0;
        let read = retried(async || {
            tries += 1;
            (tries == 3).then_some(tries)
        });
        assert_eq!(read.await, Some(3));
        assert!(begin.elapsed() < Duration::from_secs(2));
        tries = 0;
        let never = retried(async || {
            tries += 1;
            None::<()>
        });
        assert_eq!(never.await, None);
        assert_eq!(tries, 1 + RETRIES.len());
    }

    #[test]
    fn a_cover_id_depends_on_its_bytes() {
        let id = cover_id(&[1, 2, 3]);
        assert_eq!(cover_id(&[1, 2, 3]), id);
        assert_ne!(cover_id(&[1, 2, 4]), id);
        assert_ne!(cover_id(&[]), id);
        assert!(cover_id(&[7; 300_000]).chars().count() <= 128);
    }

    #[test]
    fn the_state_of_a_player() {
        for last in [Status::Playing, Status::Paused, Status::Stopped] {
            assert_eq!(status(PlaybackStatus::Playing, last), Status::Playing);
            assert_eq!(status(PlaybackStatus::Paused, last), Status::Paused);
            for raw in [
                PlaybackStatus::Closed,
                PlaybackStatus::Opened,
                PlaybackStatus::Stopped,
            ] {
                assert_eq!(status(raw, last), Status::Stopped);
            }
            assert_eq!(status(PlaybackStatus::Changing, last), last);
        }
    }

    /// 100 seconds after 1601, which is when Windows starts counting.
    const NOW_UTC: i64 = 100 * TICKS;

    fn timeline(position: f64, updated: i64) -> Timeline {
        Timeline {
            position,
            duration: 200.0,
            updated,
        }
    }

    fn at(p: &Progress, now: Instant) -> f64 {
        let mut s = no_session();
        (s.status, s.position, s.at) = (p.status, p.position, p.at);
        s.position_at(now)
    }

    fn no_session() -> Session {
        Session {
            id: String::new(),
            app: String::new(),
            app_name: String::new(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            status: Status::Stopped,
            position: 0.0,
            at: Instant::now(),
            duration: 0.0,
            can_play_pause: false,
            can_next: false,
            can_previous: false,
            cover: None,
        }
    }

    #[test]
    fn the_position_counts_from_when_windows_updated_it() {
        let now = Instant::now() + Duration::from_secs(3600);
        let new = |updated| {
            let p = Progress::new(timeline(10.0, updated), Status::Playing, now, NOW_UTC);
            at(&p, now)
        };
        assert_eq!(new(NOW_UTC), 10.0);
        assert_eq!(new(NOW_UTC - 3 * TICKS), 13.0);
        // Missing, or in the future.
        assert_eq!(new(0), 10.0);
        assert_eq!(new(NOW_UTC + TICKS), 10.0);
    }

    /// Pausing and resuming can be told before the position that belongs to
    /// it, or without one.
    #[test]
    fn a_new_state_goes_on_from_the_position_so_far() {
        let t = Instant::now() + Duration::from_secs(3600);
        let secs = Duration::from_secs;
        let old = timeline(10.0, NOW_UTC);
        let playing = Progress::new(old, Status::Playing, t, NOW_UTC);
        let paused = playing.follow(old, Status::Paused, t + secs(4), NOW_UTC + 4 * TICKS);
        assert_eq!(at(&paused, t + secs(30)), 14.0);
        let same = paused.follow(old, Status::Paused, t + secs(20), NOW_UTC + 20 * TICKS);
        assert_eq!(at(&same, t + secs(30)), 14.0);
        let resumed = same.follow(old, Status::Playing, t + secs(30), NOW_UTC + 30 * TICKS);
        assert_eq!(at(&resumed, t + secs(31)), 15.0);
        // What Windows says wins.
        let told = timeline(50.0, NOW_UTC + 31 * TICKS);
        let told = resumed.follow(told, Status::Playing, t + secs(32), NOW_UTC + 32 * TICKS);
        assert_eq!(at(&told, t + secs(32)), 51.0);
    }

    #[test]
    fn a_long_text_is_cut() {
        assert_eq!(cut("Song".into()), "Song");
        assert_eq!(cut("\u{e9}".repeat(5000)).chars().count(), MAX_TEXT_CHARS);
    }

    #[test]
    fn covers_of_the_last_songs_are_kept_for_runs_that_have_them() {
        let mut kept = Kept::default();
        let list = |c: &str| vec![c.to_string()];
        kept.listed(list("1"));
        kept.listed(list("2"));
        kept.shown = list("0");
        let mut ids = kept.ids();
        ids.sort();
        assert_eq!(ids, strings(&["0", "1", "2"]));
        for n in 3..20 {
            kept.listed(list(&n.to_string()));
        }
        let ids = kept.ids();
        assert!(ids.len() <= 2 + RECENT_COVERS, "{}", ids.len());
        assert!(ids.contains(&"19".to_string()) && ids.contains(&"18".to_string()));
        assert!(!ids.contains(&"1".to_string()));
    }

    /// Whatever this PC answers, also without a media service.
    #[test]
    fn start_and_stop_never_hang() {
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let covers = Covers::new(Arc::new(|| {}));
            for _ in 0..10 {
                let media = WindowsMedia::start(covers.clone(), || {});
                media.listen(true);
                let _ = media.sessions();
                media.listen(false);
                assert!(media.sessions().is_empty());
            }
            let _ = done.send(());
        });
        assert!(finished.recv_timeout(Duration::from_secs(10)).is_ok());
    }

    #[test]
    fn a_player_that_is_not_there_takes_no_command() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let media = WindowsMedia::start(Covers::new(Arc::new(|| {})), || {});
        let answer = media.send("no such player", Command::Next);
        assert!(!runtime.block_on(answer));
    }
}
