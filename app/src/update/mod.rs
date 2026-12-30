//! Updating Perchbar: when to check and install, and what is remembered.

pub mod helper;
pub mod leftovers;
pub mod policy;
pub mod state;
pub mod tauri_backend;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::Serialize;

use policy::StartOutcome;
use state::UpdateState;

use crate::display::truncate_chars;

/// What the user reads when an install did not get far enough to say more.
const INSTALL_FAILED: &str = "The update could not be installed";

/// How often, and after which wait, an `update.json` that is in use is read
/// again.
const READ_AGAIN: u32 = 5;
const READ_WAIT: Duration = Duration::from_millis(200);

/// The error is text for the user.
pub type Fut<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// Longer notes are left out, in bytes. They come from the internet.
pub const NOTES_MAX: usize = 256 * 1024;

/// A newer version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub version: String,
    /// `CHANGELOG.md` as it is in that version. Not signed, so only text to
    /// show.
    pub notes: Option<String>,
}

/// Finds, downloads and installs a new version.
pub trait Backend: Send + Sync {
    /// The newer version, or None. Remembers it for `download`.
    fn check(&self) -> Fut<'_, Option<Found>>;
    /// Downloads and verifies what `check` found. `progress` gets 0..=100.
    fn download<'a>(&'a self, progress: &'a (dyn Fn(u8) + Send + Sync)) -> Fut<'a, Vec<u8>>;
    /// Installs what `download` returned. Ends the process when it works, and
    /// also when it goes wrong too late to go on. An error means that this
    /// Perchbar is unharmed. May block.
    fn install(&self, bytes: &[u8]) -> Result<(), String>;
}

/// What the user is told outside the settings window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    Available(String),
    /// With the version now running.
    Updated(String),
    GaveUp(String),
}

/// A longer version is cut in the menu and in notifications.
const MAX_VERSION_CHARS: usize = 32;

/// `version` for a place with little room.
pub fn short_version(version: &str) -> String {
    let mut version = version.to_string();
    truncate_chars(&mut version, MAX_VERSION_CHARS);
    version
}

/// The PC, the preferences and the rest of Perchbar. Nothing here may block.
pub trait Env: Send + Sync {
    /// Unix seconds.
    fn now(&self) -> i64;
    /// Seconds since the last mouse or keyboard input.
    fn idle_secs(&self) -> u64;
    fn settings_open(&self) -> bool;
    /// See [`Updates::may_act_alone`].
    fn may_act_alone(&self) -> bool;
    fn check_updates(&self) -> bool;
    fn auto_update(&self) -> bool;
    /// For the strip menu.
    fn available(&self, version: Option<String>);
    fn notify(&self, notice: Notice);
    /// Opens the settings window at the update.
    fn open_settings(&self);
    /// The settings page refetches.
    fn changed(&self);
}

/// The state of updating, as the settings page shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateView {
    pub phase: Phase,
    /// The newer version, while one is known.
    pub version: Option<String>,
    /// The changelog of that version, if it came with one.
    pub notes: Option<String>,
    /// How much is downloaded.
    pub percent: Option<u8>,
    /// What went wrong.
    pub message: Option<String>,
    /// What to try again, in phase `Error`.
    pub failed: Option<Failed>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Failed {
    Check,
    /// Anything after the user or Perchbar chose to install, also the check
    /// that comes first.
    Install,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[default]
    Idle,
    Checking,
    Latest,
    Available,
    Downloading,
    Installing,
    Error,
}

/// How this copy of Perchbar looks for updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Updates {
    /// Not at all: the Store updates its own version.
    Off,
    /// Only when the user asks: dev and test runs.
    OnlyByHand,
    /// Once a day: the GitHub version.
    Daily,
}

impl Updates {
    pub fn pick(dev_mode: bool, packaged: bool) -> Updates {
        match (dev_mode, packaged) {
            (_, true) => Updates::Off,
            (true, false) => Updates::OnlyByHand,
            (false, false) => Updates::Daily,
        }
    }

    /// Whether Perchbar may do more than the user asks for: show notifications
    /// and install by itself. `exe` is the running one: without an installation
    /// there is nothing to update.
    pub fn may_act_alone(self, exe: &Path) -> bool {
        self == Updates::Daily && is_installed(exe)
    }
}

/// Whether the installer put `exe` there. Its uninstaller lies next to it.
/// Installing from any other place would replace the installed Perchbar.
pub fn is_installed(exe: &Path) -> bool {
    exe.with_file_name("uninstall.exe").is_file()
}

/// What is remembered, in memory and in `update.json`.
struct Memory {
    state: UpdateState,
    /// `update.json` could be read. If not, this run leaves the file alone, as
    /// it can hold tries.
    readable: bool,
    /// The last save worked. Without that, tries cannot be counted, so
    /// nothing installs by itself.
    saved: bool,
    /// A failed save is logged once per run.
    failure_logged: bool,
    /// The version and installer of an automatic install that was put off.
    kept: Option<(String, Vec<u8>)>,
}

/// Why an install runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// The user asked for it.
    ByHand,
    /// Nobody uses the PC.
    Idle,
    /// Perchbar just started.
    Start,
}

/// Checks for new versions, installs them and remembers what came of it.
pub struct UpdateService {
    backend: Arc<dyn Backend>,
    env: Arc<dyn Env>,
    state_path: PathBuf,
    current: String,
    /// Held across a whole check or install, so those run one at a time.
    memory: tokio::sync::Mutex<Memory>,
    /// How many checks finished. Changes only while `memory` is held.
    finished: AtomicU64,
    /// An install runs, or waits for `memory`.
    installing: AtomicBool,
    /// Never held while calling `env` or waiting.
    view: Mutex<UpdateView>,
}

impl UpdateService {
    /// Reads `state_path`. `current` is the version now running.
    pub fn new(
        backend: Arc<dyn Backend>,
        env: Arc<dyn Env>,
        state_path: PathBuf,
        current: &str,
    ) -> UpdateService {
        let state = state::load(&state_path);
        if let Err(e) = &state {
            log::warn!("cannot read {}: {e}", state_path.display());
        }
        let readable = state.is_ok();
        UpdateService {
            backend,
            env,
            current: current.to_string(),
            memory: tokio::sync::Mutex::new(Memory {
                state: state.unwrap_or_default(),
                readable,
                saved: readable,
                failure_logged: false,
                kept: None,
            }),
            state_path,
            finished: AtomicU64::new(0),
            installing: AtomicBool::new(false),
            view: Mutex::default(),
        }
    }

    /// Never waits for a check or an install.
    pub fn view(&self) -> UpdateView {
        self.lock_view().clone()
    }

    /// Settles what the last run left behind, then installs a known update if
    /// the user wants that to happen by itself. Call it once, right after
    /// launch.
    pub async fn start(&self) {
        let mut memory = self.memory.lock().await;
        self.read_again(&mut memory).await;
        let outcome = policy::on_start(&mut memory.state, &self.current);
        let gave_up = match &outcome {
            StartOutcome::Failed {
                version,
                by_hand: false,
                gave_up: true,
            } => Some(version.clone()),
            _ => None,
        };
        // Before anything else: the outcome is reported only once.
        self.save(&mut memory);
        match &outcome {
            StartOutcome::Nothing => {}
            StartOutcome::Updated(version) => log::info!("updated to {version}"),
            StartOutcome::Failed { version, .. } => {
                log::warn!("the update to {version} was not installed");
            }
        }
        let view = self.settled(&memory.state);
        let version = view.version.clone();
        self.show(view);
        if version.is_some() {
            self.env.available(version);
        }
        if matches!(outcome, StartOutcome::Updated(_)) {
            self.env.notify(Notice::Updated(self.current.clone()));
        }
        if let Some(version) = gave_up {
            self.announce(&mut memory, version, Notice::GaveUp);
        }
        if matches!(outcome, StartOutcome::Failed { by_hand: true, .. }) {
            self.env.open_settings();
            // The user is about to read what went wrong.
            return;
        }

        let s = &memory.state;
        let failures = (s.last_failed_check, s.failed_checks);
        self.install_by_itself(&mut memory, Why::Start).await;
        if memory.state.last_failed_check.is_some() {
            // Often the network is not there yet right after signing in. That
            // must not put off the daily check.
            let s = &mut memory.state;
            (s.last_failed_check, s.failed_checks) = failures;
            self.save(&mut memory);
        }
    }

    /// Checks when it is time to, and otherwise installs a known update if it
    /// may by itself. Call it every minute, from 2 minutes after launch: it
    /// compares with the clock, so sleep does not delay a check.
    pub async fn tick(&self) {
        let mut memory = self.memory.lock().await;
        if policy::check_due(&memory.state, self.env.now()) && self.env.check_updates() {
            let _running = Running(self, Failed::Check);
            self.check(&mut memory, false, Failed::Check).await;
        } else {
            self.install_by_itself(&mut memory, Why::Idle).await;
        }
    }

    /// Checks now, whatever the preferences say, for a user who sees the
    /// answer: no notice, and an old install error is gone. When a check
    /// already runs, waits for that one instead. During an install it does
    /// nothing.
    pub async fn check_now(&self) {
        if self.installing.load(Ordering::SeqCst) {
            return;
        }
        let before = self.finished.load(Ordering::SeqCst);
        let mut memory = self.memory.lock().await;
        if self.finished.load(Ordering::SeqCst) == before {
            let _running = Running(self, Failed::Check);
            self.check(&mut memory, true, Failed::Check).await;
        }
    }

    /// Runs `clean`, which may block, while no check or install runs.
    pub async fn tidy(&self, clean: impl FnOnce() + Send + 'static) {
        let _memory = self.memory.lock().await;
        let _ = tokio::task::spawn_blocking(clean).await;
    }

    /// Installs the newest version for a user who asked for it. Does nothing
    /// when an install already runs.
    pub async fn install_now(&self) {
        if self.installing.swap(true, Ordering::SeqCst) {
            return;
        }
        let _claim = Claim(&self.installing);
        let mut memory = self.memory.lock().await;
        self.install(&mut memory, Why::ByHand).await;
    }

    async fn install_by_itself(&self, memory: &mut Memory, why: Why) {
        if !self.may_install(memory, why) || self.installing.swap(true, Ordering::SeqCst) {
            return;
        }
        let _claim = Claim(&self.installing);
        self.install(memory, why).await;
    }

    /// Whether Perchbar installs updates without being asked.
    fn automatic(&self, memory: &Memory) -> bool {
        self.env.may_act_alone()
            && memory.saved
            && self.env.check_updates()
            && self.env.auto_update()
    }

    /// Whether an install of the known version may start, or go on, now.
    fn may_install(&self, memory: &Memory, why: Why) -> bool {
        let (s, env) = (&memory.state, &self.env);
        match why {
            Why::ByHand => true,
            Why::Idle => {
                self.automatic(memory)
                    && policy::may_install_idle(
                        s,
                        &self.current,
                        env.now(),
                        env.idle_secs(),
                        env.settings_open(),
                    )
            }
            Why::Start => {
                self.automatic(memory)
                    && !env.settings_open()
                    && policy::may_install_at_start(s, &self.current, env.now())
            }
        }
    }

    /// Checks again, because the last answer may be old or from an earlier run,
    /// then downloads and installs what that finds. Returns only when nothing
    /// was installed. An automatic install stops once it may not go on, such as
    /// when the user is back.
    async fn install(&self, memory: &mut Memory, why: Why) {
        let by_hand = why == Why::ByHand;
        let _running = Running(self, Failed::Install);
        let Some(version) = self.check(memory, by_hand, Failed::Install).await else {
            return;
        };
        if !self.may_install(memory, why) {
            return;
        }
        let (_, notes) = self.known(&memory.state);
        let stage = |phase, percent| {
            self.show(UpdateView {
                phase,
                version: Some(version.clone()),
                notes: notes.clone(),
                percent,
                ..UpdateView::default()
            })
        };
        let failed = |message| {
            self.show(UpdateView {
                phase: Phase::Error,
                version: Some(version.clone()),
                notes: notes.clone(),
                percent: None,
                message: Some(message),
                failed: Some(Failed::Install),
            })
        };

        let bytes = if let Some((_, bytes)) = memory.kept.take() {
            bytes
        } else {
            stage(Phase::Downloading, None);
            let progress = |percent| stage(Phase::Downloading, Some(percent));
            match self.backend.download(&progress).await {
                Ok(bytes) => bytes,
                Err(message) => {
                    let now = self.env.now();
                    policy::record_failed_download(&mut memory.state, &version, now, by_hand);
                    self.save(memory);
                    failed(message);
                    if !by_hand && policy::should_announce(&memory.state, &version, true) {
                        self.announce(memory, version.clone(), Notice::Available);
                    }
                    return;
                }
            }
        };

        if !self.may_install(memory, why) {
            log::info!("the install of {version} was put off");
            return self.keep(memory, version, bytes);
        }
        let before = memory.state.clone();
        // Before the install, which ends this process.
        policy::record_try(&mut memory.state, &version, self.env.now(), by_hand);
        self.save(memory);
        if !by_hand && !memory.saved {
            // Uncounted, it could go on forever.
            memory.state = before;
            return self.keep(memory, version, bytes);
        }
        stage(Phase::Installing, None);
        log::info!("installing {version}");
        let backend = self.backend.clone();
        // On a thread of its own, so the page still hears about it.
        let result = tokio::task::spawn_blocking(move || backend.install(&bytes)).await;
        if let Err(message) = result.unwrap_or_else(|_| Err(INSTALL_FAILED.to_string())) {
            memory.state.installing = None;
            memory.state.last_error = Some(message.clone());
            let gave_up = !by_hand && policy::out_of_tries(&memory.state, &version);
            self.save(memory);
            failed(message);
            if gave_up {
                self.announce(memory, version.clone(), Notice::GaveUp);
            }
        }
    }

    /// Stops an install before it began, without another download later.
    fn keep(&self, memory: &mut Memory, version: String, bytes: Vec<u8>) {
        memory.kept = Some((version, bytes));
        self.show(self.settled(&memory.state));
    }

    /// Returns the newer version, if there is one. `part_of` is what fails when
    /// the check does.
    async fn check(&self, memory: &mut Memory, by_hand: bool, part_of: Failed) -> Option<String> {
        let (version, notes) = self.known(&memory.state);
        self.show(UpdateView {
            phase: Phase::Checking,
            version,
            notes,
            ..UpdateView::default()
        });
        let found = match self.backend.check().await {
            Ok(found) => {
                let found = found.filter(|f| policy::is_newer(&f.version, &self.current));
                let version = found.as_ref().map(|f| f.version.clone());
                self.check_succeeded(memory, found, by_hand);
                version
            }
            Err(message) => {
                let s = &mut memory.state;
                s.last_failed_check = Some(self.env.now());
                s.failed_checks = s.failed_checks.saturating_add(1);
                self.save(memory);
                let (version, notes) = self.known(&memory.state);
                self.show(UpdateView {
                    phase: Phase::Error,
                    version,
                    notes,
                    percent: None,
                    message: Some(message),
                    failed: Some(part_of),
                });
                None
            }
        };
        self.finished.fetch_add(1, Ordering::SeqCst);
        found
    }

    fn check_succeeded(&self, memory: &mut Memory, found: Option<Found>, by_hand: bool) {
        let (found, notes) = match found {
            Some(f) => (Some(f.version), f.notes.filter(|n| fits(n))),
            None => (None, None),
        };
        let s = &mut memory.state;
        s.last_check = Some(self.env.now());
        s.last_failed_check = None;
        s.failed_checks = 0;
        // The error of a failed install stays while a background check finds
        // that same version.
        if by_hand || found.is_none() || found != s.found {
            s.last_error = None;
        }
        if by_hand && found.is_some() && self.env.may_act_alone() {
            s.announced = found.clone();
        }
        s.found = found.clone();
        s.found_notes = notes;
        if memory.kept.as_ref().map(|(version, _)| version) != found.as_ref() {
            memory.kept = None;
        }
        self.save(memory);
        let mut view = self.settled(&memory.state);
        if view.phase == Phase::Idle {
            view.phase = Phase::Latest;
        }
        self.show(view);
        self.env.available(found.clone());

        let Some(version) = found else { return };
        let auto = self.automatic(memory);
        if policy::should_announce(&memory.state, &version, auto) {
            self.announce(memory, version, Notice::Available);
        }
    }

    /// Tells the user about `version`, and remembers that. A Perchbar that may
    /// not leaves it to the installed one, which has the same `update.json`.
    fn announce(&self, memory: &mut Memory, version: String, notice: fn(String) -> Notice) {
        if !self.env.may_act_alone() {
            return;
        }
        memory.state.announced = Some(version.clone());
        // Saved first, so a crash cannot repeat the notice.
        self.save(memory);
        self.env.notify(notice(version));
    }

    /// Another program, such as a virus scanner, can hold `update.json` for a
    /// moment.
    async fn read_again(&self, memory: &mut Memory) {
        for _ in 0..READ_AGAIN {
            if memory.readable {
                return;
            }
            tokio::time::sleep(READ_WAIT).await;
            if let Ok(state) = state::load(&self.state_path) {
                memory.state = state;
                memory.readable = true;
                memory.saved = true;
            }
        }
        if !memory.readable {
            log::warn!("left {} alone in this run", self.state_path.display());
        }
    }

    /// What there is to see while nothing runs.
    fn settled(&self, s: &UpdateState) -> UpdateView {
        let (version, notes) = self.known(s);
        UpdateView {
            phase: match (&s.last_error, &version) {
                (Some(_), _) => Phase::Error,
                (None, Some(_)) => Phase::Available,
                (None, None) => Phase::Idle,
            },
            version,
            notes,
            percent: None,
            message: s.last_error.clone(),
            // Only the error of an install is kept.
            failed: s.last_error.as_ref().map(|_| Failed::Install),
        }
    }

    /// The found version and its notes, as long as it is newer than this one.
    fn known(&self, s: &UpdateState) -> (Option<String>, Option<String>) {
        match &s.found {
            Some(v) if policy::is_newer(v, &self.current) => {
                (Some(v.clone()), s.found_notes.clone())
            }
            _ => (None, None),
        }
    }

    fn save(&self, memory: &mut Memory) {
        if !memory.readable {
            return;
        }
        let result = state::save(&self.state_path, &memory.state);
        memory.saved = result.is_ok();
        if let Err(e) = result {
            if !std::mem::replace(&mut memory.failure_logged, true) {
                log::warn!("cannot save {}: {e}", self.state_path.display());
            }
        }
    }

    fn show(&self, view: UpdateView) {
        *self.lock_view() = view;
        self.env.changed();
    }

    fn lock_view(&self) -> MutexGuard<'_, UpdateView> {
        self.view.lock().unwrap_or_else(|p| p.into_inner())
    }
}

fn fits(notes: &str) -> bool {
    let fits = notes.len() <= NOTES_MAX;
    if !fits {
        log::warn!("left out release notes of {} bytes", notes.len());
    }
    fits
}

/// Marks the install as over, however it ends.
struct Claim<'a>(&'a AtomicBool);

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Shows an error when a check or install stops halfway, as by a panic, so the
/// page does not wait forever. Drop it before the lock on `memory`.
struct Running<'a>(&'a UpdateService, Failed);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut view = self.0.view();
        if matches!(
            view.phase,
            Phase::Checking | Phase::Downloading | Phase::Installing
        ) {
            view.phase = Phase::Error;
            view.percent = None;
            view.message = Some("Something went wrong".to_string());
            view.failed = Some(self.1);
            self.0.show(view);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::policy::{DAY, IDLE_SECS};
    use crate::update::state::Installing;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicI64, AtomicUsize};
    use std::sync::{OnceLock, Weak};
    use tokio::sync::Semaphore;

    const T: i64 = 1_800_000_000;
    const OFFLINE: &str = "Cannot reach GitHub to check for updates";

    #[derive(Default)]
    struct FakeBackend {
        answers: Mutex<VecDeque<Result<Option<Found>, String>>>,
        checks: AtomicUsize,
        /// None is a good download.
        download_error: Mutex<Option<String>>,
        downloads: AtomicUsize,
        install_error: Mutex<Option<String>>,
        /// What was installed, with what `update.json` had by then.
        installs: Mutex<Vec<(Vec<u8>, UpdateState)>>,
        state_path: PathBuf,
        /// When set, a check waits for a permit before it answers.
        gate: Option<Semaphore>,
        /// The same for a download, after it got to 42%.
        download_gate: Mutex<Option<Arc<Semaphore>>>,
        download_panics: AtomicBool,
    }

    impl Backend for FakeBackend {
        fn check(&self) -> Fut<'_, Option<Found>> {
            Box::pin(async {
                self.checks.fetch_add(1, Ordering::SeqCst);
                if let Some(gate) = &self.gate {
                    gate.acquire().await.unwrap().forget();
                }
                self.answers.lock().unwrap().pop_front().expect("an answer")
            })
        }
        fn download<'a>(&'a self, progress: &'a (dyn Fn(u8) + Send + Sync)) -> Fut<'a, Vec<u8>> {
            Box::pin(async {
                self.downloads.fetch_add(1, Ordering::SeqCst);
                progress(42);
                let gate = self.download_gate.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                assert!(!self.download_panics.load(Ordering::SeqCst), "a panic");
                let error = self.download_error.lock().unwrap().clone();
                error.map_or_else(|| Ok(b"installer".to_vec()), Err)
            })
        }
        fn install(&self, bytes: &[u8]) -> Result<(), String> {
            let saved = state::load(&self.state_path).unwrap_or_default();
            self.installs.lock().unwrap().push((bytes.to_vec(), saved));
            self.install_error
                .lock()
                .unwrap()
                .clone()
                .map_or(Ok(()), Err)
        }
    }

    struct FakeEnv {
        now: AtomicI64,
        idle: AtomicU64,
        settings_open: AtomicBool,
        acts_alone: AtomicBool,
        check_updates: AtomicBool,
        auto_update: AtomicBool,
        available: Mutex<Vec<Option<String>>>,
        /// Each notice, with what `update.json` had as announced by then.
        notices: Mutex<Vec<(Notice, Option<String>)>>,
        changes: AtomicUsize,
        opened: AtomicUsize,
        state_path: PathBuf,
        /// Each view the page could have seen.
        views: Mutex<Vec<UpdateView>>,
        service: OnceLock<Weak<UpdateService>>,
    }

    impl Env for FakeEnv {
        fn now(&self) -> i64 {
            self.now.load(Ordering::SeqCst)
        }
        fn idle_secs(&self) -> u64 {
            self.idle.load(Ordering::SeqCst)
        }
        fn settings_open(&self) -> bool {
            self.settings_open.load(Ordering::SeqCst)
        }
        fn may_act_alone(&self) -> bool {
            self.acts_alone.load(Ordering::SeqCst)
        }
        fn check_updates(&self) -> bool {
            self.check_updates.load(Ordering::SeqCst)
        }
        fn auto_update(&self) -> bool {
            self.auto_update.load(Ordering::SeqCst)
        }
        fn available(&self, version: Option<String>) {
            self.available.lock().unwrap().push(version);
        }
        fn notify(&self, notice: Notice) {
            let saved = state::load(&self.state_path).unwrap_or_default().announced;
            self.notices.lock().unwrap().push((notice, saved));
        }
        fn open_settings(&self) {
            self.opened.fetch_add(1, Ordering::SeqCst);
        }
        fn changed(&self) {
            self.changes.fetch_add(1, Ordering::SeqCst);
            if let Some(service) = self.service.get().and_then(Weak::upgrade) {
                self.views.lock().unwrap().push(service.view());
            }
        }
    }

    struct Rig {
        service: Arc<UpdateService>,
        backend: Arc<FakeBackend>,
        env: Arc<FakeEnv>,
        dir: tempfile::TempDir,
    }

    fn found(version: &str) -> Result<Option<Found>, String> {
        Ok(Some(Found {
            version: version.to_string(),
            notes: None,
        }))
    }

    fn found_with(version: &str, notes: &str) -> Result<Option<Found>, String> {
        Ok(Some(Found {
            version: version.to_string(),
            notes: Some(notes.to_string()),
        }))
    }

    impl Rig {
        fn new(answers: impl IntoIterator<Item = Result<Option<Found>, String>>) -> Rig {
            Rig::build(answers, None, |_| {})
        }

        /// `prepare` gets the path of `update.json` before the service reads it.
        fn build(
            answers: impl IntoIterator<Item = Result<Option<Found>, String>>,
            gate: Option<Semaphore>,
            prepare: impl FnOnce(&Path),
        ) -> Rig {
            let dir = tempfile::tempdir().unwrap();
            let state_path = dir.path().join("update.json");
            prepare(&state_path);
            let backend = Arc::new(FakeBackend {
                answers: Mutex::new(answers.into_iter().collect()),
                gate,
                state_path: state_path.clone(),
                ..FakeBackend::default()
            });
            let env = Arc::new(FakeEnv {
                now: AtomicI64::new(T),
                idle: AtomicU64::new(IDLE_SECS),
                settings_open: AtomicBool::new(false),
                acts_alone: AtomicBool::new(true),
                check_updates: AtomicBool::new(true),
                auto_update: AtomicBool::new(false),
                available: Mutex::default(),
                notices: Mutex::default(),
                changes: AtomicUsize::new(0),
                opened: AtomicUsize::new(0),
                state_path: state_path.clone(),
                views: Mutex::default(),
                service: OnceLock::new(),
            });
            let service = UpdateService::new(backend.clone(), env.clone(), state_path, "0.4.0");
            let service = Arc::new(service);
            let _ = env.service.set(Arc::downgrade(&service));
            Rig {
                service,
                backend,
                env,
                dir,
            }
        }

        fn a_day_later(&self) {
            self.env.now.fetch_add(DAY, Ordering::SeqCst);
        }

        fn checks(&self) -> usize {
            self.backend.checks.load(Ordering::SeqCst)
        }

        fn downloads(&self) -> usize {
            self.backend.downloads.load(Ordering::SeqCst)
        }

        fn installs(&self) -> Vec<(Vec<u8>, UpdateState)> {
            self.backend.installs.lock().unwrap().clone()
        }

        fn opened(&self) -> usize {
            self.env.opened.load(Ordering::SeqCst)
        }

        fn available(&self) -> Vec<Option<String>> {
            self.env.available.lock().unwrap().clone()
        }

        fn notices(&self) -> Vec<Notice> {
            let notices = self.env.notices.lock().unwrap();
            notices.iter().map(|(n, _)| n.clone()).collect()
        }

        fn saved(&self) -> UpdateState {
            state::load(&self.dir.path().join("update.json")).unwrap()
        }
    }

    fn view(phase: Phase, version: Option<&str>, message: Option<&str>) -> UpdateView {
        UpdateView {
            phase,
            version: version.map(str::to_string),
            notes: None,
            percent: None,
            message: message.map(str::to_string),
            failed: None,
        }
    }

    fn failed(what: Failed, version: Option<&str>, message: &str) -> UpdateView {
        UpdateView {
            failed: Some(what),
            ..view(Phase::Error, version, Some(message))
        }
    }

    #[tokio::test]
    async fn tick_checks_when_due_and_the_daily_check_is_on() {
        let rig = Rig::new([Ok(None)]);
        rig.env.check_updates.store(false, Ordering::SeqCst);
        rig.service.tick().await;
        assert_eq!(rig.checks(), 0);
        rig.env.check_updates.store(true, Ordering::SeqCst);
        rig.service.tick().await;
        assert_eq!(rig.checks(), 1);
        rig.service.tick().await;
        assert_eq!(rig.checks(), 1, "not due yet");
        assert_eq!(rig.saved().last_check, Some(T));
    }

    #[tokio::test]
    async fn check_now_works_with_the_daily_check_off() {
        let rig = Rig::new([Ok(None)]);
        rig.env.check_updates.store(false, Ordering::SeqCst);
        rig.service.check_now().await;
        assert_eq!(rig.checks(), 1);
        assert_eq!(rig.service.view(), view(Phase::Latest, None, None));
        assert_eq!(
            rig.env.changes.load(Ordering::SeqCst),
            2,
            "checking, latest"
        );
    }

    #[tokio::test]
    async fn a_found_version_is_shown_in_menu_and_view_and_announced_once() {
        let rig = Rig::new([found("0.5.0"), found("0.5.0")]);
        rig.service.tick().await;
        rig.a_day_later();
        rig.service.tick().await;
        assert_eq!(rig.checks(), 2);
        assert_eq!(rig.available().last(), Some(&Some("0.5.0".into())));
        let expected = view(Phase::Available, Some("0.5.0"), None);
        assert_eq!(rig.service.view(), expected);
        assert_eq!(rig.notices(), [Notice::Available("0.5.0".into())]);
    }

    #[tokio::test]
    async fn announced_is_saved_before_the_notice() {
        let rig = Rig::new([found("0.5.0")]);
        rig.service.tick().await;
        let notices = rig.env.notices.lock().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].1.as_deref(), Some("0.5.0"));
    }

    #[tokio::test]
    async fn a_withdrawn_version_disappears() {
        let rig = Rig::new([found("0.5.0"), Ok(None)]);
        rig.service.tick().await;
        rig.a_day_later();
        rig.service.tick().await;
        assert_eq!(rig.available().last(), Some(&None));
        assert_eq!(rig.service.view(), view(Phase::Latest, None, None));
        assert_eq!(rig.saved().found, None);
    }

    #[tokio::test]
    async fn a_version_that_is_not_newer_is_not_an_update() {
        let rig = Rig::new([found("0.4.0+build")]);
        rig.service.tick().await;
        assert_eq!(rig.service.view(), view(Phase::Latest, None, None));
        assert!(rig.notices().is_empty());
    }

    #[tokio::test]
    async fn a_failed_background_check_is_quiet() {
        let rig = Rig::new([Err(OFFLINE.into())]);
        rig.service.tick().await;
        assert!(rig.notices().is_empty());
        assert_eq!(rig.service.view(), failed(Failed::Check, None, OFFLINE));
        let saved = rig.saved();
        assert_eq!(saved.failed_checks, 1);
        assert_eq!(saved.last_failed_check, Some(T));
        assert_eq!(saved.last_error, None, "only for failed installs");
    }

    #[tokio::test]
    async fn notes_reach_the_view_and_survive_a_restart() {
        let rig = Rig::new([found_with("0.5.0", "New.")]);
        rig.service.tick().await;
        assert_eq!(rig.service.view().notes.as_deref(), Some("New."));
        let saved = rig.saved();
        assert_eq!(saved.found_notes.as_deref(), Some("New."));

        let rig = Rig::build([], None, |path| state::save(path, &saved).unwrap());
        rig.service.start().await;
        assert_eq!(rig.service.view().notes.as_deref(), Some("New."));
    }

    #[tokio::test]
    async fn notes_go_with_a_withdrawn_version() {
        let rig = Rig::new([found_with("0.5.0", "New."), Ok(None)]);
        rig.service.check_now().await;
        rig.service.check_now().await;
        assert_eq!(rig.service.view().notes, None);
        assert_eq!(rig.saved().found_notes, None);
    }

    #[tokio::test]
    async fn notes_go_after_the_update() {
        let rig = Rig::build([], None, |path| {
            let saved = UpdateState {
                found: Some("0.4.0".into()),
                found_notes: Some("Installed.".into()),
                ..UpdateState::default()
            };
            state::save(path, &saved).unwrap();
        });
        rig.service.start().await;
        assert_eq!(rig.service.view(), view(Phase::Idle, None, None));
    }

    #[tokio::test]
    async fn notes_stay_during_and_after_a_failed_check() {
        let rig = Rig::build(
            [found_with("0.5.0", "New."), Err(OFFLINE.into())],
            Some(Semaphore::new(1)),
            |_| {},
        );
        rig.service.check_now().await;
        let service = rig.service.clone();
        let second = tokio::spawn(async move { service.check_now().await });
        while rig.checks() < 2 {
            tokio::task::yield_now().await;
        }
        assert_eq!(rig.service.view().phase, Phase::Checking);
        assert_eq!(rig.service.view().notes.as_deref(), Some("New."));
        rig.backend.gate.as_ref().unwrap().add_permits(1);
        second.await.unwrap();
        assert_eq!(rig.service.view().phase, Phase::Error);
        assert_eq!(rig.service.view().notes.as_deref(), Some("New."));
    }

    #[tokio::test]
    async fn too_long_notes_are_dropped() {
        for (len, kept) in [(NOTES_MAX, true), (NOTES_MAX + 1, false)] {
            let rig = Rig::new([found_with("0.5.0", &"x".repeat(len))]);
            rig.service.tick().await;
            assert_eq!(rig.service.view().version.as_deref(), Some("0.5.0"));
            assert_eq!(rig.service.view().notes.is_some(), kept, "{len}");
            assert_eq!(rig.saved().found_notes.is_some(), kept, "{len}");
        }
    }

    #[tokio::test]
    async fn a_failed_check_keeps_a_known_version() {
        let rig = Rig::new([found("0.5.0"), Err(OFFLINE.into())]);
        rig.service.tick().await;
        rig.a_day_later();
        rig.service.tick().await;
        assert_eq!(rig.checks(), 2);
        assert!(!rig.available().contains(&None));
        let expected = failed(Failed::Check, Some("0.5.0"), OFFLINE);
        assert_eq!(rig.service.view(), expected);
        assert_eq!(rig.saved().found.as_deref(), Some("0.5.0"));
    }

    #[tokio::test]
    async fn a_good_check_ends_a_row_of_failed_ones() {
        let rig = Rig::new([Err(OFFLINE.into()), Ok(None)]);
        rig.service.check_now().await;
        rig.service.check_now().await;
        let saved = rig.saved();
        assert_eq!((saved.failed_checks, saved.last_failed_check), (0, None));
    }

    #[tokio::test]
    async fn a_found_version_is_back_after_a_restart() {
        let rig = Rig::build([], None, |path| {
            let saved = UpdateState {
                found: Some("0.5.0".into()),
                ..UpdateState::default()
            };
            state::save(path, &saved).unwrap();
        });
        rig.service.start().await;
        assert_eq!(rig.available(), [Some("0.5.0".to_string())]);
        let expected = view(Phase::Available, Some("0.5.0"), None);
        assert_eq!(rig.service.view(), expected);
        assert_eq!(rig.checks(), 0);
    }

    fn failed_install(path: &Path) {
        let saved = UpdateState {
            found: Some("0.5.0".into()),
            installing: Some(Installing {
                version: "0.5.0".into(),
                by_hand: true,
            }),
            ..UpdateState::default()
        };
        state::save(path, &saved).unwrap();
    }

    #[tokio::test]
    async fn a_failed_install_shows_at_start_and_is_settled_on_disk() {
        let rig = Rig::build([], None, failed_install);
        rig.service.start().await;
        let message = "Perchbar 0.5.0 could not be installed";
        let expected = failed(Failed::Install, Some("0.5.0"), message);
        assert_eq!(rig.service.view(), expected);
        let saved = rig.saved();
        assert_eq!(saved.installing, None, "reported only once");
        assert_eq!(saved.last_error.as_deref(), Some(message));
    }

    #[tokio::test]
    async fn a_background_check_keeps_an_install_error() {
        let rig = Rig::build([found("0.5.0")], None, failed_install);
        rig.service.start().await;
        let before = rig.service.view();
        assert_eq!(before.phase, Phase::Error);
        rig.service.tick().await;
        assert_eq!(rig.checks(), 1);
        assert_eq!(rig.service.view(), before);
        assert_eq!(rig.saved().last_error, before.message);
    }

    #[tokio::test]
    async fn a_check_by_hand_clears_an_install_error() {
        let rig = Rig::build([found("0.5.0")], None, failed_install);
        rig.service.start().await;
        rig.service.check_now().await;
        let expected = view(Phase::Available, Some("0.5.0"), None);
        assert_eq!(rig.service.view(), expected);
        assert_eq!(rig.saved().last_error, None);
    }

    #[tokio::test]
    async fn a_version_found_by_hand_is_not_announced() {
        let rig = Rig::new([found("0.5.0"), found("0.5.0")]);
        rig.service.check_now().await;
        assert_eq!(rig.saved().announced.as_deref(), Some("0.5.0"));
        rig.a_day_later();
        rig.service.tick().await;
        assert_eq!(rig.checks(), 2);
        assert!(rig.notices().is_empty());
    }

    #[tokio::test]
    async fn an_install_error_goes_when_its_version_does() {
        for answer in [Ok(None), found("0.6.0")] {
            let rig = Rig::build([answer], None, failed_install);
            rig.service.start().await;
            rig.service.tick().await;
            assert_eq!(rig.saved().last_error, None);
        }
    }

    #[tokio::test]
    async fn check_now_waits_for_a_running_check() {
        let rig = Rig::build([found("0.5.0")], Some(Semaphore::new(0)), |_| {});
        let service = rig.service.clone();
        let first = tokio::spawn(async move { service.tick().await });
        while rig.checks() == 0 {
            tokio::task::yield_now().await;
        }
        // The view answers while the check runs.
        assert_eq!(rig.service.view().phase, Phase::Checking);
        let service = rig.service.clone();
        let second = tokio::spawn(async move { service.check_now().await });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(!second.is_finished());
        rig.backend.gate.as_ref().unwrap().add_permits(1);
        first.await.unwrap();
        second.await.unwrap();
        assert_eq!(rig.checks(), 1);
        assert_eq!(rig.service.view().phase, Phase::Available);
        // The background check decides.
        assert_eq!(rig.notices(), [Notice::Available("0.5.0".into())]);
    }

    #[tokio::test]
    async fn automatic_installing_replaces_the_notice() {
        let rig = Rig::new([found("0.5.0")]);
        rig.env.auto_update.store(true, Ordering::SeqCst);
        rig.service.tick().await;
        assert!(rig.notices().is_empty());
        assert_eq!(rig.service.view().phase, Phase::Available);
    }

    #[tokio::test]
    async fn unwritable_state_blocks_automatic_installs() {
        let rig = Rig::build([found("0.5.0"), found("0.5.0")], None, |path| {
            std::fs::create_dir(path).unwrap();
        });
        rig.env.auto_update.store(true, Ordering::SeqCst);
        rig.service.tick().await;
        rig.service.tick().await;
        assert_eq!(rig.checks(), 1, "the check is still remembered");
        rig.a_day_later();
        rig.service.tick().await;
        assert!(rig.installs().is_empty());
        // It will not install by itself, so the user is told, once.
        assert_eq!(rig.notices(), [Notice::Available("0.5.0".into())]);
    }

    /// 0.5.0 was found an hour ago, and the user turned automatic installing on.
    fn automatic(answers: impl IntoIterator<Item = Result<Option<Found>, String>>) -> Rig {
        automatic_with(answers, |_| {})
    }

    fn automatic_with(
        answers: impl IntoIterator<Item = Result<Option<Found>, String>>,
        change: impl FnOnce(&mut UpdateState),
    ) -> Rig {
        let rig = Rig::build(answers, None, |path| {
            let mut saved = UpdateState {
                found: Some("0.5.0".into()),
                found_notes: Some("New.".into()),
                last_check: Some(T - 3600),
                ..UpdateState::default()
            };
            change(&mut saved);
            state::save(path, &saved).unwrap();
        });
        rig.env.auto_update.store(true, Ordering::SeqCst);
        rig
    }

    fn tries(times: &[i64]) -> impl FnOnce(&mut UpdateState) + '_ {
        |s| {
            s.tries_version = Some("0.5.0".into());
            s.tries = times.to_vec();
        }
    }

    impl Rig {
        fn idle(&self, secs: u64) {
            self.env.idle.store(secs, Ordering::SeqCst);
        }

        /// Runs `meanwhile` while the download that `work` starts is halfway.
        async fn during_download<F>(&self, work: F, meanwhile: impl FnOnce(&Rig))
        where
            F: Future<Output = ()> + Send + 'static,
        {
            let gate = Arc::new(Semaphore::new(0));
            *self.backend.download_gate.lock().unwrap() = Some(gate.clone());
            let before = self.downloads();
            let work = tokio::spawn(work);
            for _ in 0..1000 {
                tokio::task::yield_now().await;
            }
            assert_eq!(self.downloads(), before + 1, "it downloads");
            meanwhile(self);
            gate.add_permits(1);
            work.await.unwrap();
            *self.backend.download_gate.lock().unwrap() = None;
        }

        fn tick(&self) -> impl Future<Output = ()> + Send + 'static {
            let service = self.service.clone();
            async move { service.tick().await }
        }
    }

    #[tokio::test]
    async fn idle_installs_a_known_update() {
        let rig = automatic([found("0.5.0")]);
        rig.idle(IDLE_SECS - 1);
        rig.service.tick().await;
        assert_eq!(rig.checks(), 0, "not idle for long enough");
        rig.idle(IDLE_SECS);
        rig.service.tick().await;
        assert_eq!((rig.checks(), rig.downloads()), (1, 1));
        let installs = rig.installs();
        assert_eq!(installs.len(), 1);
        let saved = &installs[0].1;
        assert_eq!(saved.tries, [T], "saved before the install");
        let by_itself = Installing {
            version: "0.5.0".into(),
            by_hand: false,
        };
        assert_eq!(saved.installing.as_ref(), Some(&by_itself));
        assert!(rig.notices().is_empty());
        assert_eq!(rig.opened(), 0);
    }

    #[tokio::test]
    async fn an_update_found_by_the_daily_check_installs_while_idle() {
        let rig = Rig::new([found("0.5.0"), found("0.5.0")]);
        rig.env.auto_update.store(true, Ordering::SeqCst);
        rig.service.start().await;
        rig.service.tick().await;
        rig.service.tick().await;
        assert_eq!((rig.downloads(), rig.installs().len()), (1, 1));
        assert!(rig.notices().is_empty());
    }

    #[tokio::test]
    async fn nothing_installs_by_itself_where_it_may_not() {
        type TurnOff = fn(&Rig);
        let turn_off: [(&str, TurnOff); 3] = [
            ("automatic installing off", |r| {
                r.env.auto_update.store(false, Ordering::SeqCst)
            }),
            ("daily check off", |r| {
                r.env.check_updates.store(false, Ordering::SeqCst)
            }),
            ("Store version, test run or not installed", |r| {
                r.env.acts_alone.store(false, Ordering::SeqCst)
            }),
        ];
        for (why, turn_off) in turn_off {
            let rig = automatic([]);
            turn_off(&rig);
            rig.service.start().await;
            rig.service.tick().await;
            assert_eq!((rig.checks(), rig.downloads()), (0, 0), "{why}");
        }
        let rig = automatic([]);
        // A folder where the temporary file goes makes every save fail.
        std::fs::create_dir(rig.dir.path().join("update.json.tmp")).unwrap();
        rig.service.start().await;
        rig.service.tick().await;
        assert_eq!((rig.checks(), rig.downloads()), (0, 0), "not saved");
    }

    #[tokio::test]
    async fn nothing_installs_by_itself_until_the_user_turns_it_on() {
        use crate::prefs::{self, AppPrefs};
        let new = serde_json::to_string(&AppPrefs::new(true)).unwrap();
        for json in [
            new.as_str(),
            r#"{"autostart":true,"checkUpdates":true}"#,
            // As 0.3.0 wrote it.
            r#"{"autostart":true,"side":"tray","edgeOffset":0}"#,
            r#"{"autostart":true,"autoUpdate":"yes"}"#,
            r#"{"autostart":true,"autoUpdate":1}"#,
            "{",
        ] {
            let rig = automatic([]);
            let path = rig.dir.path().join("app.json");
            std::fs::write(&path, json).unwrap();
            let auto = prefs::is_on(&path, |p| p.auto_update);
            rig.env.auto_update.store(auto, Ordering::SeqCst);
            rig.service.start().await;
            rig.service.tick().await;
            assert_eq!((rig.checks(), rig.downloads()), (0, 0), "{json}");
        }
    }

    #[tokio::test]
    async fn coming_back_during_the_download_stops_the_install() {
        let rig = automatic([found("0.5.0"), found("0.5.0")]);
        rig.during_download(rig.tick(), |rig| rig.idle(0)).await;
        assert!(rig.installs().is_empty());
        let saved = rig.saved();
        assert_eq!((saved.tries, saved.installing), (vec![], None));
        assert_eq!(rig.service.view().phase, Phase::Available);
        rig.service.tick().await;
        assert_eq!(rig.checks(), 1, "the user is still there");

        rig.idle(IDLE_SECS);
        rig.service.tick().await;
        assert_eq!(rig.installs().len(), 1);
        assert_eq!(rig.installs()[0].0, b"installer");
        assert_eq!((rig.checks(), rig.downloads()), (2, 1), "downloaded once");
    }

    #[tokio::test]
    async fn opening_settings_during_the_download_stops_the_install() {
        let open = |rig: &Rig| rig.env.settings_open.store(true, Ordering::SeqCst);
        let rig = automatic([found("0.5.0"), found("0.5.0")]);
        rig.during_download(rig.tick(), open).await;
        assert!(rig.installs().is_empty());
        assert!(rig.saved().tries.is_empty());
        // The user can install it from there, without another download.
        assert_eq!(rig.service.view().phase, Phase::Available);
        rig.service.install_now().await;
        assert_eq!((rig.downloads(), rig.installs().len()), (1, 1));

        let rig = automatic([found("0.5.0")]);
        let service = rig.service.clone();
        let start = async move { service.start().await };
        rig.during_download(start, open).await;
        assert!(rig.installs().is_empty(), "at the start too");
    }

    #[tokio::test]
    async fn turning_it_off_during_the_download_stops_the_install() {
        let rig = automatic([found("0.5.0")]);
        let off = |rig: &Rig| rig.env.auto_update.store(false, Ordering::SeqCst);
        rig.during_download(rig.tick(), off).await;
        assert!(rig.installs().is_empty());
        assert!(rig.saved().tries.is_empty());
    }

    #[tokio::test]
    async fn a_kept_download_of_another_version_is_not_installed() {
        let rig = automatic([found("0.5.0"), found("0.6.0")]);
        rig.during_download(rig.tick(), |rig| rig.idle(0)).await;
        rig.idle(IDLE_SECS);
        rig.service.tick().await;
        assert_eq!((rig.downloads(), rig.installs().len()), (2, 1));
    }

    #[tokio::test]
    async fn a_try_that_cannot_be_saved_is_not_made() {
        let rig = automatic([found("0.5.0")]);
        let block = |rig: &Rig| {
            std::fs::create_dir(rig.dir.path().join("update.json.tmp")).unwrap();
        };
        rig.during_download(rig.tick(), block).await;
        assert!(rig.installs().is_empty());
        assert_eq!(rig.service.view().phase, Phase::Available);
        rig.service.tick().await;
        assert_eq!(rig.checks(), 1);
    }

    /// The daily check finds `version`, and its download fails.
    async fn failed_day(rig: &Rig, version: &str) {
        *rig.backend.download_error.lock().unwrap() = Some("The download failed".into());
        let answers = [found(version), found(version)];
        rig.backend.answers.lock().unwrap().extend(answers);
        rig.a_day_later();
        let before = rig.downloads();
        rig.service.tick().await;
        rig.service.tick().await;
        assert_eq!(rig.downloads(), before + 1);
    }

    #[tokio::test]
    async fn the_third_failed_download_is_told_once() {
        let rig = automatic([]);
        failed_day(&rig, "0.5.0").await;
        failed_day(&rig, "0.5.0").await;
        assert!(rig.notices().is_empty());

        // The count survives a restart.
        let saved = rig.saved();
        let now = rig.env.now.load(Ordering::SeqCst);
        let rig = automatic_with([], |s| *s = saved);
        rig.env.now.store(now, Ordering::SeqCst);
        rig.service.start().await;
        assert_eq!(rig.downloads(), 0);
        failed_day(&rig, "0.5.0").await;
        let told = [Notice::Available("0.5.0".into())];
        assert_eq!(rig.notices(), told);
        assert_eq!(rig.saved().announced.as_deref(), Some("0.5.0"));
        failed_day(&rig, "0.5.0").await;
        assert_eq!(rig.notices(), told, "but it was tried again");
        failed_day(&rig, "0.6.0").await;
        failed_day(&rig, "0.6.0").await;
        assert_eq!(rig.notices(), told, "another version starts again");
    }

    #[tokio::test]
    async fn a_perchbar_that_may_not_notify_leaves_the_notice_to_the_installed_one() {
        let rig = automatic_with([found("0.5.0"), found("0.5.0")], |s| {
            tries(&[T - 2 * DAY])(s);
            policy::record_try(s, "0.5.0", T - DAY, false);
        });
        rig.env.acts_alone.store(false, Ordering::SeqCst);
        rig.service.start().await;
        rig.a_day_later();
        rig.service.tick().await;
        rig.service.check_now().await;
        assert_eq!(rig.checks(), 2);
        assert!(rig.notices().is_empty());
        assert_eq!(rig.saved().announced, None);
    }

    /// Automatic, with an `update.json` that is in use.
    fn in_use(before: &UpdateState) -> (Rig, std::fs::File) {
        use std::os::windows::fs::OpenOptionsExt;
        let mut busy = None;
        let answers = [found("0.5.0"), found("0.5.0"), found("0.5.0")];
        let rig = Rig::build(answers, None, |path| {
            state::save(path, before).unwrap();
            let mut open = std::fs::File::options();
            busy = Some(open.read(true).share_mode(0).open(path).unwrap());
        });
        rig.env.auto_update.store(true, Ordering::SeqCst);
        (rig, busy.unwrap())
    }

    #[tokio::test(start_paused = true)]
    async fn a_state_that_is_in_use_for_a_moment_is_read() {
        let mut before = UpdateState {
            found: Some("0.5.0".into()),
            ..UpdateState::default()
        };
        tries(&[T - 60])(&mut before);
        let (rig, busy) = in_use(&before);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(700)).await;
            drop(busy);
        });
        rig.service.start().await;
        assert_eq!(rig.service.view().version.as_deref(), Some("0.5.0"));
        assert_eq!(rig.checks(), 0, "the try counts");
        // And it is written again.
        rig.service.tick().await;
        assert_eq!(rig.saved().last_check, Some(T));
        assert_eq!(rig.saved().tries, [T - 60]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unreadable_state_is_left_alone() {
        let mut before = UpdateState::default();
        tries(&[T - DAY])(&mut before);
        let (rig, busy) = in_use(&before);
        rig.service.start().await;
        // Free again, but too late.
        drop(busy);
        for _ in 0..3 {
            rig.service.tick().await;
        }
        assert_eq!((rig.checks(), rig.downloads()), (1, 0));
        assert_eq!(rig.notices(), [Notice::Available("0.5.0".into())]);
        rig.service.check_now().await;
        assert_eq!(rig.service.view().phase, Phase::Available);
        rig.service.install_now().await;
        assert_eq!(rig.installs().len(), 1, "by hand");
        assert_eq!(rig.saved(), before);
    }

    #[tokio::test]
    async fn next_start_installs_without_idle() {
        let rig = automatic([found("0.5.0")]);
        rig.idle(0);
        rig.service.start().await;
        assert_eq!((rig.checks(), rig.downloads()), (1, 1));
        assert_eq!(rig.installs()[0].1.tries, [T]);
        assert!(rig.notices().is_empty());
    }

    #[tokio::test]
    async fn next_start_without_internet_waits_for_idle() {
        let rig = automatic([Err(OFFLINE.into()), found("0.5.0")]);
        rig.idle(0);
        rig.service.start().await;
        assert_eq!((rig.checks(), rig.downloads()), (1, 0));
        let saved = rig.saved();
        assert!(saved.tries.is_empty());
        // The network is often not there yet. The next check is not put off.
        assert_eq!((saved.failed_checks, saved.last_failed_check), (0, None));
        rig.service.tick().await;
        assert_eq!(rig.checks(), 1);
        rig.idle(IDLE_SECS);
        rig.service.tick().await;
        assert_eq!(rig.installs().len(), 1);
    }

    #[tokio::test]
    async fn idle_without_internet_does_not_check_every_minute() {
        let rig = automatic([Err(OFFLINE.into())]);
        for _ in 0..10 {
            rig.service.tick().await;
        }
        assert_eq!((rig.checks(), rig.downloads()), (1, 0));
    }

    #[tokio::test]
    async fn a_failed_idle_install_is_not_repeated_at_the_next_start() {
        let rig = automatic_with([], |s| {
            tries(&[T - 60])(s);
            s.installing = Some(Installing {
                version: "0.5.0".into(),
                by_hand: false,
            });
        });
        rig.service.start().await;
        rig.service.tick().await;
        assert_eq!((rig.checks(), rig.downloads()), (0, 0));
        assert!(rig.notices().is_empty(), "the first failure is quiet");
        assert_eq!(rig.opened(), 0);
        let view = rig.service.view();
        assert_eq!(
            (view.phase, view.failed),
            (Phase::Error, Some(Failed::Install))
        );
        assert_eq!(view.notes.as_deref(), Some("New."));
    }

    #[tokio::test]
    async fn nothing_installs_by_itself_right_after_a_failure_by_hand() {
        let rig = automatic_with([], |s| policy::record_try(s, "0.5.0", T, true));
        rig.service.start().await;
        assert_eq!((rig.opened(), rig.checks()), (1, 0));
    }

    #[tokio::test]
    async fn gives_up_after_two_and_says_so_once() {
        let rig = automatic_with([found("0.5.0")], |s| {
            tries(&[T - 2 * DAY])(s);
            policy::record_try(s, "0.5.0", T - DAY, false);
        });
        rig.service.start().await;
        assert_eq!(rig.notices(), [Notice::GaveUp("0.5.0".into())]);
        assert_eq!((rig.checks(), rig.opened()), (0, 0));
        rig.service.start().await;
        // Nor does a check that finds it again announce it.
        rig.a_day_later();
        rig.service.tick().await;
        rig.service.tick().await;
        assert_eq!((rig.checks(), rig.downloads()), (1, 0));
        assert_eq!(rig.notices().len(), 1);
    }

    #[tokio::test]
    async fn gives_up_when_the_second_installer_does_not_start() {
        let rig = automatic_with([found("0.5.0")], tries(&[T - DAY]));
        *rig.backend.install_error.lock().unwrap() = Some("no".into());
        rig.service.tick().await;
        assert_eq!(rig.notices(), [Notice::GaveUp("0.5.0".into())]);
        assert_eq!(rig.saved().announced.as_deref(), Some("0.5.0"));
        assert_eq!(rig.opened(), 0);
        rig.service.start().await;
        assert_eq!(rig.notices().len(), 1);
    }

    #[tokio::test]
    async fn a_failure_by_hand_after_giving_up_is_not_giving_up_again() {
        let rig = automatic_with([], |s| {
            tries(&[T - 3 * DAY, T - 2 * DAY])(s);
            policy::record_try(s, "0.5.0", T, true);
        });
        rig.service.start().await;
        assert!(rig.notices().is_empty());
        assert_eq!(rig.opened(), 1);
    }

    #[tokio::test]
    async fn a_good_update_says_so_once() {
        for by_hand in [false, true] {
            let rig = Rig::build([], None, |path| {
                let mut saved = UpdateState::default();
                policy::record_try(&mut saved, "0.4.0", T, by_hand);
                state::save(path, &saved).unwrap();
            });
            rig.service.start().await;
            rig.service.start().await;
            assert_eq!(rig.notices(), [Notice::Updated("0.4.0".into())]);
        }
    }

    #[tokio::test]
    async fn a_failed_download_waits_for_the_next_check() {
        let rig = automatic([found("0.5.0"), found("0.5.0"), found("0.5.0")]);
        *rig.backend.download_error.lock().unwrap() = Some("The download failed".into());
        for _ in 0..10 {
            rig.service.tick().await;
        }
        assert_eq!(rig.downloads(), 1);
        assert!(rig.saved().tries.is_empty());
        let view = rig.service.view();
        assert_eq!(view.message.as_deref(), Some("The download failed"));
        assert_eq!((view.failed, rig.opened()), (Some(Failed::Install), 0));

        *rig.backend.download_error.lock().unwrap() = None;
        rig.a_day_later();
        rig.service.tick().await;
        rig.service.tick().await;
        assert_eq!((rig.downloads(), rig.installs().len()), (2, 1));
    }

    #[tokio::test]
    async fn an_older_version_after_a_withdrawn_one_is_announced() {
        // The check inside the install is the one that finds it.
        for ticks in [1, 5] {
            let rig = automatic_with([found("0.4.5")], tries(&[T - 2 * DAY]));
            for _ in 0..ticks {
                rig.service.tick().await;
            }
            assert_eq!((rig.checks(), rig.downloads()), (1, 0));
            assert_eq!(rig.notices(), [Notice::Available("0.4.5".into())]);
        }
    }

    #[tokio::test]
    async fn version_and_notes_switch_together_during_an_install() {
        let rig = automatic([found_with("0.6.0", "Newer.")]);
        rig.service.tick().await;
        let views = rig.env.views.lock().unwrap();
        let of = |phase| views.iter().filter(move |v| v.phase == phase);
        assert_eq!(of(Phase::Checking).count(), 1);
        for (phase, version, notes) in [
            (Phase::Checking, "0.5.0", "New."),
            (Phase::Downloading, "0.6.0", "Newer."),
            (Phase::Installing, "0.6.0", "Newer."),
        ] {
            assert!(of(phase).count() > 0, "{phase:?}");
            for view in of(phase) {
                assert_eq!(view.version.as_deref(), Some(version), "{phase:?}");
                assert_eq!(view.notes.as_deref(), Some(notes), "{phase:?}");
            }
        }
    }

    #[tokio::test]
    async fn an_automatic_install_does_not_hold_up_the_page() {
        let rig = automatic([found("0.5.0")]);
        let service = rig.service.clone();
        let clicks = move |_: &Rig| {
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            assert_eq!(service.view().phase, Phase::Downloading);
            for mut click in [
                Box::pin(service.check_now()) as Pin<Box<dyn Future<Output = ()>>>,
                Box::pin(service.install_now()),
            ] {
                assert!(click.as_mut().poll(&mut cx).is_ready());
            }
        };
        rig.during_download(rig.tick(), clicks).await;
        assert_eq!((rig.checks(), rig.installs().len()), (1, 1));
    }

    #[tokio::test]
    async fn install_now_saves_the_try_before_installing() {
        let rig = Rig::new([found("0.5.0")]);
        rig.service.install_now().await;
        let installs = rig.installs();
        assert_eq!(installs.len(), 1);
        let (bytes, saved) = &installs[0];
        assert_eq!(bytes, b"installer");
        let by_hand = Installing {
            version: "0.5.0".into(),
            by_hand: true,
        };
        assert_eq!(saved.installing.as_ref(), Some(&by_hand));
        assert!(saved.tries.is_empty(), "only automatic tries count");
        let views = rig.env.views.lock().unwrap();
        let phases: Vec<Phase> = views.iter().map(|v| v.phase).collect();
        let expected = [
            Phase::Checking,
            Phase::Available,
            Phase::Downloading,
            Phase::Downloading,
            Phase::Installing,
        ];
        assert_eq!(phases[..5], expected);
        assert!(rig.notices().is_empty());
    }

    #[tokio::test]
    async fn install_now_takes_the_newest_version() {
        let rig = Rig::new([found("0.5.0"), found("0.6.0")]);
        rig.service.check_now().await;
        rig.service.install_now().await;
        assert_eq!(rig.checks(), 2);
        let installing = rig.installs()[0].1.installing.clone().unwrap();
        assert_eq!(installing.version, "0.6.0");
        assert_eq!(rig.available().last(), Some(&Some("0.6.0".into())));
    }

    #[tokio::test]
    async fn install_now_without_a_newer_version_installs_nothing() {
        let rig = Rig::new([found("0.5.0"), Ok(None)]);
        rig.service.check_now().await;
        rig.service.install_now().await;
        assert_eq!(rig.service.view(), view(Phase::Latest, None, None));
        assert_eq!((rig.downloads(), rig.installs().len()), (0, 0));
    }

    #[tokio::test]
    async fn install_now_after_a_failed_check_installs_nothing() {
        let rig = Rig::new([found("0.5.0"), Err(OFFLINE.into())]);
        rig.service.check_now().await;
        rig.service.install_now().await;
        let expected = failed(Failed::Install, Some("0.5.0"), OFFLINE);
        assert_eq!(rig.service.view(), expected);
        assert_eq!((rig.downloads(), rig.installs().len()), (0, 0));
    }

    #[tokio::test]
    async fn a_failed_download_installs_nothing() {
        let rig = Rig::new([found("0.5.0")]);
        *rig.backend.download_error.lock().unwrap() = Some("The download failed".into());
        rig.service.install_now().await;
        let expected = failed(Failed::Install, Some("0.5.0"), "The download failed");
        assert_eq!(rig.service.view(), expected);
        let saved = rig.saved();
        assert_eq!(saved.installing, None);
        assert_eq!(saved.download_failed_at, Some(T));
        assert!(rig.installs().is_empty());
    }

    #[tokio::test]
    async fn an_install_that_did_not_start_can_be_tried_again() {
        let rig = Rig::new([found("0.5.0"), found("0.5.0")]);
        let message = "Cannot prepare the update";
        *rig.backend.install_error.lock().unwrap() = Some(message.into());
        rig.service.install_now().await;
        let expected = failed(Failed::Install, Some("0.5.0"), message);
        assert_eq!(rig.service.view(), expected);
        let saved = rig.saved();
        assert_eq!(
            saved.installing, None,
            "nothing to settle at the next start"
        );
        assert_eq!(saved.last_error.as_deref(), Some(message));
        rig.service.install_now().await;
        assert_eq!(rig.installs().len(), 2);
    }

    #[tokio::test]
    async fn an_install_by_hand_goes_on_without_a_saved_state() {
        let rig = Rig::build([found("0.5.0")], None, |path| {
            std::fs::create_dir(path).unwrap();
        });
        rig.service.install_now().await;
        assert_eq!(rig.installs().len(), 1);
    }

    #[tokio::test]
    async fn notes_stay_during_an_install_and_after_it_failed() {
        let rig = Rig::new([found_with("0.5.0", "New.")]);
        *rig.backend.install_error.lock().unwrap() = Some("no".into());
        let gate = Arc::new(Semaphore::new(0));
        *rig.backend.download_gate.lock().unwrap() = Some(gate.clone());
        let service = rig.service.clone();
        let install = tokio::spawn(async move { service.install_now().await });
        while rig.downloads() == 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(rig.service.view().phase, Phase::Downloading);
        assert_eq!(rig.service.view().notes.as_deref(), Some("New."));
        gate.add_permits(1);
        install.await.unwrap();
        assert_eq!(rig.installs()[0].1.found_notes.as_deref(), Some("New."));
        assert_eq!(rig.service.view().phase, Phase::Error);
        assert_eq!(rig.service.view().notes.as_deref(), Some("New."));
        assert_eq!(rig.saved().found_notes.as_deref(), Some("New."));
    }

    #[tokio::test]
    async fn two_installs_at_once_run_one() {
        let rig = Rig::new([found("0.5.0")]);
        let gate = Arc::new(Semaphore::new(0));
        *rig.backend.download_gate.lock().unwrap() = Some(gate.clone());
        let service = rig.service.clone();
        let first = tokio::spawn(async move { service.install_now().await });
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert_eq!(rig.downloads(), 1);
        // Both return while the first one still downloads.
        rig.service.install_now().await;
        rig.service.check_now().await;
        let downloading = UpdateView {
            percent: Some(42),
            ..view(Phase::Downloading, Some("0.5.0"), None)
        };
        assert_eq!(rig.service.view(), downloading);
        gate.add_permits(1);
        first.await.unwrap();
        assert_eq!((rig.checks(), rig.downloads()), (1, 1));
        assert_eq!(rig.installs().len(), 1);
    }

    #[tokio::test]
    async fn install_now_waits_for_a_running_check() {
        let answers = [found("0.5.0"), found("0.5.0")];
        let rig = Rig::build(answers, Some(Semaphore::new(0)), |_| {});
        let service = rig.service.clone();
        let check = tokio::spawn(async move { service.check_now().await });
        while rig.checks() == 0 {
            tokio::task::yield_now().await;
        }
        let service = rig.service.clone();
        let install = tokio::spawn(async move { service.install_now().await });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(rig.checks(), 1);
        assert!(!install.is_finished());
        rig.backend.gate.as_ref().unwrap().add_permits(2);
        check.await.unwrap();
        install.await.unwrap();
        assert_eq!((rig.checks(), rig.installs().len()), (2, 1));
    }

    #[tokio::test]
    async fn a_failed_install_by_hand_opens_settings_after_the_restart() {
        let rig = Rig::build([], None, failed_install);
        rig.service.start().await;
        assert_eq!(rig.opened(), 1);
        assert!(rig.notices().is_empty());
        assert_eq!(rig.service.view().phase, Phase::Error);
        // Settled, so not again at the start after that.
        rig.service.start().await;
        assert_eq!(rig.opened(), 1);
    }

    #[tokio::test]
    async fn a_failed_automatic_install_does_not_open_settings() {
        let rig = Rig::build([], None, |path| {
            let mut saved = UpdateState::default();
            policy::record_try(&mut saved, "0.5.0", T, false);
            state::save(path, &saved).unwrap();
        });
        rig.service.start().await;
        assert_eq!(rig.opened(), 0);
    }

    #[tokio::test]
    async fn a_panic_does_not_leave_the_page_waiting() {
        let rig = Rig::new([found("0.5.0"), found("0.5.0")]);
        rig.backend.download_panics.store(true, Ordering::SeqCst);
        let service = rig.service.clone();
        let install = tokio::spawn(async move { service.install_now().await });
        assert!(install.await.unwrap_err().is_panic());
        let message = "Something went wrong";
        let expected = failed(Failed::Install, Some("0.5.0"), message);
        assert_eq!(rig.service.view(), expected);
        // And it can be tried again.
        rig.backend.download_panics.store(false, Ordering::SeqCst);
        rig.service.install_now().await;
        assert_eq!(rig.installs().len(), 1);

        // Without an answer the check panics.
        let service = rig.service.clone();
        let check = tokio::spawn(async move { service.check_now().await });
        assert!(check.await.unwrap_err().is_panic());
        let expected = failed(Failed::Check, Some("0.5.0"), message);
        assert_eq!(rig.service.view(), expected);
    }

    #[tokio::test]
    async fn cleaning_up_waits_for_an_install() {
        let rig = Rig::new([found("0.5.0")]);
        let gate = Arc::new(Semaphore::new(0));
        *rig.backend.download_gate.lock().unwrap() = Some(gate.clone());
        let service = rig.service.clone();
        let install = tokio::spawn(async move { service.install_now().await });
        while rig.downloads() == 0 {
            tokio::task::yield_now().await;
        }
        let cleaned = Arc::new(AtomicBool::new(false));
        let (service, done) = (rig.service.clone(), cleaned.clone());
        let tidy = tokio::spawn(async move {
            let clean = move || done.store(true, Ordering::SeqCst);
            service.tidy(clean).await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!cleaned.load(Ordering::SeqCst));
        gate.add_permits(1);
        install.await.unwrap();
        tidy.await.unwrap();
        assert!(cleaned.load(Ordering::SeqCst));
    }

    #[test]
    fn an_installed_perchbar_has_an_uninstaller() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("perchbar.exe");
        assert!(!is_installed(&exe));
        std::fs::create_dir(dir.path().join("uninstall.exe")).unwrap();
        assert!(!is_installed(&exe));
        std::fs::remove_dir(dir.path().join("uninstall.exe")).unwrap();
        std::fs::write(dir.path().join("uninstall.exe"), "x").unwrap();
        assert!(is_installed(&exe));
    }

    #[test]
    fn who_checks_for_updates() {
        assert_eq!(Updates::pick(false, false), Updates::Daily);
        assert_eq!(Updates::pick(true, false), Updates::OnlyByHand);
        // The Store updates its own version, in a test run as well.
        assert_eq!(Updates::pick(false, true), Updates::Off);
        assert_eq!(Updates::pick(true, true), Updates::Off);
    }

    #[test]
    fn only_the_installed_github_version_acts_alone() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("perchbar.exe");
        assert!(!Updates::Daily.may_act_alone(&exe), "not installed");

        std::fs::write(dir.path().join("uninstall.exe"), "").unwrap();
        assert!(Updates::Daily.may_act_alone(&exe));
        assert!(!Updates::OnlyByHand.may_act_alone(&exe));
        assert!(!Updates::Off.may_act_alone(&exe));
    }

    #[test]
    fn view_as_the_page_gets_it() {
        let json = serde_json::to_value(view(Phase::Latest, None, None)).unwrap();
        let expected = serde_json::json!({
            "phase": "latest", "version": null, "notes": null, "percent": null, "message": null,
            "failed": null
        });
        assert_eq!(json, expected);
        let json = serde_json::to_value(failed(Failed::Install, None, "no")).unwrap();
        assert_eq!(json["failed"], "install");
        let json = serde_json::to_value(failed(Failed::Check, None, "no")).unwrap();
        assert_eq!(json["failed"], "check");
    }
}
