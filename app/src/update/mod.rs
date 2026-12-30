//! Updating Perchbar: when to check and install, and what is remembered.

pub mod policy;
pub mod state;
pub mod tauri_backend;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::Serialize;

use policy::StartOutcome;
use state::UpdateState;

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
    /// Ends the process when it works.
    fn install(&self, bytes: &[u8]) -> Result<(), String>;
}

/// What the user is told outside the settings window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    Available(String),
    Updated(String),
    GaveUp(String),
}

/// The PC, the preferences and the rest of Perchbar. Nothing here may block.
pub trait Env: Send + Sync {
    /// Unix seconds.
    fn now(&self) -> i64;
    /// Seconds since the last mouse or keyboard input.
    fn idle_secs(&self) -> u64;
    fn settings_open(&self) -> bool;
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
}

/// What is remembered, in memory and in `update.json`.
struct Memory {
    state: UpdateState,
    /// The last save worked. Without that, tries cannot be counted, so
    /// nothing installs by itself.
    saved: bool,
    /// A failed save is logged once per run.
    failure_logged: bool,
}

/// Checks for new versions and remembers what came of it.
pub struct UpdateService {
    backend: Arc<dyn Backend>,
    env: Arc<dyn Env>,
    state_path: PathBuf,
    current: String,
    /// Held across a whole check, so those run one at a time.
    memory: tokio::sync::Mutex<Memory>,
    /// How many checks finished. Changes only while `memory` is held.
    finished: AtomicU64,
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
        UpdateService {
            backend,
            env,
            current: current.to_string(),
            memory: tokio::sync::Mutex::new(Memory {
                state: state::load(&state_path),
                saved: true,
                failure_logged: false,
            }),
            state_path,
            finished: AtomicU64::new(0),
            view: Mutex::default(),
        }
    }

    /// Never waits for a check.
    pub fn view(&self) -> UpdateView {
        self.lock_view().clone()
    }

    /// Settles what the last run left behind. Call it once, right after
    /// launch.
    pub async fn start(&self) {
        let mut memory = self.memory.lock().await;
        let outcome = policy::on_start(&mut memory.state, &self.current);
        // Before anything else: the outcome is reported only once.
        self.save(&mut memory);
        match outcome {
            StartOutcome::Nothing => {}
            StartOutcome::Updated(version) => log::info!("updated to {version}"),
            StartOutcome::Failed { version, .. } => {
                log::warn!("the update to {version} was not installed");
            }
        }
        let (version, notes) = self.known(&memory.state);
        self.show(UpdateView {
            phase: match (&memory.state.last_error, &version) {
                (Some(_), _) => Phase::Error,
                (None, Some(_)) => Phase::Available,
                (None, None) => Phase::Idle,
            },
            version: version.clone(),
            notes,
            percent: None,
            message: memory.state.last_error.clone(),
        });
        if version.is_some() {
            self.env.available(version);
        }
    }

    /// Checks when it is time to. Call it every minute, from 2 minutes after
    /// launch: it compares with the clock, so sleep does not delay a check.
    pub async fn tick(&self) {
        let mut memory = self.memory.lock().await;
        if policy::check_due(&memory.state, self.env.now()) && self.env.check_updates() {
            self.check(&mut memory, false).await;
        }
    }

    /// Checks now, whatever the preferences say, for a user who sees the
    /// answer: no notice, and an old install error is gone. When a check
    /// already runs, waits for that one instead.
    pub async fn check_now(&self) {
        let before = self.finished.load(Ordering::SeqCst);
        let mut memory = self.memory.lock().await;
        if self.finished.load(Ordering::SeqCst) == before {
            self.check(&mut memory, true).await;
        }
    }

    async fn check(&self, memory: &mut Memory, by_hand: bool) {
        let (version, notes) = self.known(&memory.state);
        self.show(UpdateView {
            phase: Phase::Checking,
            version,
            notes,
            ..UpdateView::default()
        });
        match self.backend.check().await {
            Ok(found) => {
                let found = found.filter(|f| policy::is_newer(&f.version, &self.current));
                self.check_succeeded(memory, found, by_hand);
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
                });
            }
        }
        self.finished.fetch_add(1, Ordering::SeqCst);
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
        if by_hand && found.is_some() {
            s.announced = found.clone();
        }
        s.found = found.clone();
        s.found_notes = notes.clone();
        let message = s.last_error.clone();
        self.save(memory);
        self.show(UpdateView {
            phase: match (&message, &found) {
                (Some(_), _) => Phase::Error,
                (None, Some(_)) => Phase::Available,
                (None, None) => Phase::Latest,
            },
            version: found.clone(),
            notes,
            percent: None,
            message,
        });
        self.env.available(found.clone());

        let Some(version) = found else { return };
        let auto = memory.saved && self.env.auto_update();
        if policy::should_announce(&memory.state, &version, auto) {
            memory.state.announced = Some(version.clone());
            // Saved first, so a crash cannot repeat the notice.
            self.save(memory);
            self.env.notify(Notice::Available(version));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::policy::{DAY, IDLE_SECS};
    use crate::update::state::Installing;
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize};
    use tokio::sync::Semaphore;

    const T: i64 = 1_800_000_000;
    const OFFLINE: &str = "Cannot reach GitHub to check for updates";

    #[derive(Default)]
    struct FakeBackend {
        answers: Mutex<VecDeque<Result<Option<Found>, String>>>,
        checks: AtomicUsize,
        installs: AtomicUsize,
        /// When set, a check waits for a permit before it answers.
        gate: Option<Semaphore>,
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
        fn download<'a>(&'a self, _progress: &'a (dyn Fn(u8) + Send + Sync)) -> Fut<'a, Vec<u8>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn install(&self, _bytes: &[u8]) -> Result<(), String> {
            self.installs.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct FakeEnv {
        now: AtomicI64,
        check_updates: AtomicBool,
        auto_update: AtomicBool,
        available: Mutex<Vec<Option<String>>>,
        /// Each notice, with what `update.json` had as announced by then.
        notices: Mutex<Vec<(Notice, Option<String>)>>,
        changes: AtomicUsize,
        state_path: PathBuf,
    }

    impl Env for FakeEnv {
        fn now(&self) -> i64 {
            self.now.load(Ordering::SeqCst)
        }
        fn idle_secs(&self) -> u64 {
            IDLE_SECS
        }
        fn settings_open(&self) -> bool {
            false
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
            let saved = state::load(&self.state_path).announced;
            self.notices.lock().unwrap().push((notice, saved));
        }
        fn open_settings(&self) {}
        fn changed(&self) {
            self.changes.fetch_add(1, Ordering::SeqCst);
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
                ..FakeBackend::default()
            });
            let env = Arc::new(FakeEnv {
                now: AtomicI64::new(T),
                check_updates: AtomicBool::new(true),
                auto_update: AtomicBool::new(false),
                available: Mutex::default(),
                notices: Mutex::default(),
                changes: AtomicUsize::new(0),
                state_path: state_path.clone(),
            });
            let service = UpdateService::new(backend.clone(), env.clone(), state_path, "0.4.0");
            Rig {
                service: Arc::new(service),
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

        fn available(&self) -> Vec<Option<String>> {
            self.env.available.lock().unwrap().clone()
        }

        fn notices(&self) -> Vec<Notice> {
            let notices = self.env.notices.lock().unwrap();
            notices.iter().map(|(n, _)| n.clone()).collect()
        }

        fn saved(&self) -> UpdateState {
            state::load(&self.dir.path().join("update.json"))
        }
    }

    fn view(phase: Phase, version: Option<&str>, message: Option<&str>) -> UpdateView {
        UpdateView {
            phase,
            version: version.map(str::to_string),
            notes: None,
            percent: None,
            message: message.map(str::to_string),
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
        assert_eq!(rig.service.view(), view(Phase::Error, None, Some(OFFLINE)));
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
        let expected = view(Phase::Error, Some("0.5.0"), Some(OFFLINE));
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
        let expected = view(Phase::Error, Some("0.5.0"), Some(message));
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
        assert_eq!(rig.backend.installs.load(Ordering::SeqCst), 0);
        // It will not install by itself, so the user is told, once.
        assert_eq!(rig.notices(), [Notice::Available("0.5.0".into())]);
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
    fn view_as_the_page_gets_it() {
        let json = serde_json::to_value(view(Phase::Latest, None, None)).unwrap();
        let expected = serde_json::json!({
            "phase": "latest", "version": null, "notes": null, "percent": null, "message": null
        });
        assert_eq!(json, expected);
    }
}
