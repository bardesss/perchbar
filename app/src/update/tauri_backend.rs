//! The parts of updating that need Tauri and Windows: the updater plugin
//! behind [`Backend`], and the running app behind [`Env`].

use std::future::Future;
use std::io;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};
use tauri_plugin_updater::{Error, Update, UpdaterBuilder, UpdaterExt};

use crate::notify;
use crate::prefs::{self, AppPrefs};
use crate::proxy::{no_connection, Proxies};
use crate::sandbox::describe;
use crate::settings_window::{self, StateBridge, FOCUS_UPDATE};
use crate::strip::{self, StripEvent};
use crate::update::{helper, state, Backend, Env, Found, Fut, Notice, INSTALL_FAILED};

const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);

const CHECK_FAILED: &str = "Cannot reach GitHub to check for updates";
const PROXY_FAILED: &str = "Cannot reach GitHub through the proxy set in Windows";
const SCRIPT_FAILED: &str =
    "Cannot reach GitHub. The proxy setup script set in Windows could not be used";
const UNUSABLE_ANSWER: &str = "GitHub gave no usable answer. Try again later";
const DOWNLOAD_FAILED: &str = "The download failed";
const BAD_SIGNATURE: &str = "The update is not signed by Perchbar and was not installed";
const NOT_PREPARED: &str = "Cannot prepare the update";
const NOT_STARTED: &str = "The installer did not start";

/// Tauri's updater. It takes the address and the public key from
/// `tauri.conf.json`; its plugin must be registered.
pub struct TauriBackend {
    app: AppHandle,
    proxies: Option<Proxies>,
    /// What the last good check found. Never held while waiting.
    found: Mutex<Option<Update>>,
    handover: Arc<Handover>,
}

impl TauriBackend {
    /// `stop_strip` runs right before the installer starts.
    pub fn new(
        app: AppHandle,
        state_path: PathBuf,
        stop_strip: impl Fn() + Send + Sync + 'static,
    ) -> TauriBackend {
        let handle = app.clone();
        let close = move || {
            stop_strip();
            // What the plugin's own hook does, which ours replaces.
            handle.cleanup_before_exit();
        };
        let save = move || {
            if let Err(e) = state::save_error(&state_path, NOT_STARTED) {
                log::warn!("cannot save {}: {e}", state_path.display());
            }
        };
        let ends = Ends {
            save: Box::new(save),
            kill: Box::new(kill),
        };
        TauriBackend {
            app,
            proxies: Proxies::windows(),
            found: Mutex::new(None),
            handover: Arc::new(Handover::new(close, ends)),
        }
    }

    fn lock_found(&self) -> MutexGuard<'_, Option<Update>> {
        lock(&self.found)
    }

    async fn ask(&self) -> Result<Option<Update>, Error> {
        let handover = self.handover.clone();
        let updater = with_proxy(self.app.updater_builder(), self.proxies.clone())
            .timeout(CHECK_TIMEOUT)
            // An `Update` keeps the hook of the updater that found it.
            .on_before_exit(move || handover.before_exit())
            .build()?;
        through_proxies(self.proxies.as_ref(), || updater.check()).await
    }
}

/// The hosts of an update: the check and the download start at the first,
/// which redirects to the second.
const HOSTS: [&str; 2] = ["github.com", "release-assets.githubusercontent.com"];

/// Finds the proxy for GitHub before `send`. If a setup script names several
/// and the first cannot be reached, it sends once more with the next.
async fn through_proxies<T, F: Future<Output = Result<T, Error>>>(
    proxies: Option<&Proxies>,
    mut send: impl FnMut() -> F,
) -> Result<T, Error> {
    if let Some(proxies) = proxies {
        proxies.prepare(HOSTS).await;
    }
    let sent = Instant::now();
    let result = send().await;
    if let (Err(Error::Reqwest(e)), Some(proxies)) = (&result, proxies) {
        let url = proxies.last_connected();
        let url = url.filter(|_| e.is_connect() && no_connection(e));
        if url.is_some_and(|url| proxies.set_aside(&url, sent)) {
            return send().await;
        }
    }
    result
}

/// Makes the check use the proxy, and the download of what it finds.
fn with_proxy(builder: UpdaterBuilder, proxies: Option<Proxies>) -> UpdaterBuilder {
    let Some(proxies) = proxies else {
        return builder;
    };
    builder.configure_client(move |client| client.proxy(client_proxy(proxies.clone())))
}

fn client_proxy(proxies: Proxies) -> updater_reqwest::Proxy {
    updater_reqwest::Proxy::custom(move |url| proxies.proxy_to_connect(url))
}

impl Backend for TauriBackend {
    fn check(&self) -> Fut<'_, Option<Found>> {
        Box::pin(async {
            let update = self.ask().await.map_err(|e| {
                let text = check_error(&e, self.proxies.as_ref());
                log::warn!("cannot check for updates: {}", cause(e));
                text.to_string()
            })?;
            let found = update.as_ref().map(|u| Found {
                version: u.version.clone(),
                notes: u.body.clone(),
            });
            *self.lock_found() = update;
            Ok(found)
        })
    }

    fn download<'a>(&'a self, progress: &'a (dyn Fn(u8) + Send + Sync)) -> Fut<'a, Vec<u8>> {
        Box::pin(async move {
            let found = self.lock_found().clone();
            let Some(mut update) = found else {
                log::warn!("nothing to download: no check found an update in this run");
                return Err(DOWNLOAD_FAILED.to_string());
            };
            update.timeout = Some(DOWNLOAD_TIMEOUT);
            let download = || {
                let mut done = 0u64;
                let mut last = None;
                let on_chunk = move |len: usize, total: Option<u64>| {
                    done += len as u64;
                    let now = total.map(|total| percent(done, total));
                    if let Some(p) = now.filter(|_| now != last) {
                        last = now;
                        progress(p);
                    }
                };
                update.download(on_chunk, || {})
            };
            let result = through_proxies(self.proxies.as_ref(), download).await;
            result.map_err(|e| {
                let text = download_error(&e);
                log::warn!("cannot download {}: {}", update.version, cause(e));
                text.to_string()
            })
        })
    }

    fn install(&self, bytes: &[u8]) -> Result<(), String> {
        let found = self.lock_found().clone();
        let Some(update) = found else {
            log::warn!("nothing to install: no check found an update in this run");
            return Err(INSTALL_FAILED.to_string());
        };
        let prepared = std::env::current_exe()
            .and_then(|exe| self.handover.prepare(&exe, &std::env::temp_dir()));
        prepared.map_err(|e| {
            log::warn!("cannot copy Perchbar for the restart: {e}");
            NOT_PREPARED.to_string()
        })?;

        self.handover.install(|| update.install(bytes))
    }
}

/// How long the installer gets to start once Perchbar begins to close. Then
/// Perchbar ends by itself, while the helper has time left to bring it back.
const HANDOVER_LIMIT: Duration = Duration::from_secs(4 * 60);
/// How long that end waits for its last steps.
const LAST_STEPS_LIMIT: Duration = Duration::from_secs(5);

/// What the updater's hook panics with to stop an install without a helper.
struct NoHelper;

/// How Perchbar ends when the installer did not start.
struct Ends {
    /// Saves why, for the next start.
    save: Box<dyn Fn() + Send + Sync>,
    /// Ends the process.
    kill: Box<dyn Fn() + Send + Sync>,
}

/// `std::process::exit` ends all other threads, the watchdog too, and then lets
/// each DLL clean up. One that was starting the installer can hang there.
fn kill() {
    use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    // SAFETY: a constant pseudo handle; nothing runs after this.
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), 0) };
}

/// Hands Perchbar over to the installer, with a helper that brings it back.
struct Handover {
    /// Takes down what the user sees of Perchbar.
    close: Box<dyn Fn() + Send + Sync>,
    ends: Ends,
    /// Set by the first to save; the installer and the watchdog can both end
    /// Perchbar.
    saving: AtomicBool,
    /// [`HANDOVER_LIMIT`] and [`LAST_STEPS_LIMIT`], shorter in tests.
    limit: Duration,
    last_steps_limit: Duration,
    /// The helper's exe, and the one it starts.
    files: Mutex<Option<(PathBuf, PathBuf)>>,
    /// Set once it runs, and from then on Perchbar has to end.
    helper: Mutex<Option<Child>>,
}

impl Handover {
    fn new(close: impl Fn() + Send + Sync + 'static, ends: Ends) -> Handover {
        Handover {
            close: Box::new(close),
            ends,
            saving: AtomicBool::new(false),
            limit: HANDOVER_LIMIT,
            last_steps_limit: LAST_STEPS_LIMIT,
            files: Mutex::new(None),
            helper: Mutex::new(None),
        }
    }

    fn prepare(&self, exe: &Path, temp: &Path) -> io::Result<()> {
        let copy = helper::prepare(exe, temp)?;
        *lock(&self.files) = Some((copy, exe.to_path_buf()));
        Ok(())
    }

    /// Runs `start`, the plugin's install, which calls [`Handover::before_exit`]
    /// and ends the process when it works. An error means that Perchbar can go
    /// on.
    fn install(&self, start: impl FnOnce() -> Result<(), Error>) -> Result<(), String> {
        // Stopping without a helper depends on this, so no build may set
        // `panic = "abort"`.
        let text = match catch_unwind(AssertUnwindSafe(start)) {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(e)) => {
                let text = install_error(&e);
                log::warn!("cannot install the update: {}", cause(e));
                text
            }
            Err(panic) if panic.is::<NoHelper>() => NOT_PREPARED,
            Err(_) => {
                log::error!("the install panicked");
                INSTALL_FAILED
            }
        };
        if lock(&self.helper).is_some() {
            // The strip is gone. The helper sees no installer and starts
            // Perchbar.
            if let Err(e) = self.keep_helper() {
                log::error!("cannot start the restart helper again: {e}");
            }
            self.save_once();
            (self.ends.kill)();
        } else {
            self.cancel();
        }
        Err(text.to_string())
    }

    /// The updater's hook: the plugin starts the installer right after it.
    /// Without a helper there is no install.
    fn before_exit(self: &Arc<Self>) {
        let child = self.launch().or_else(|_| self.launch());
        let child = child.unwrap_or_else(|e| {
            log::warn!("cannot start the restart helper: {e}");
            // Not `panic!`, which would write to the console.
            resume_unwind(Box::new(NoHelper))
        });
        *lock(&self.helper) = Some(child);
        let this = self.clone();
        let watchdog = std::thread::Builder::new().spawn(move || {
            std::thread::sleep(this.limit);
            this.end_whatever_hangs();
        });
        if let Err(e) = watchdog {
            log::warn!("cannot watch the start of the installer: {e}");
        }
        (self.close)();
    }

    /// Each last step can hang by now, so each has a thread of its own, and
    /// together they get [`LAST_STEPS_LIMIT`].
    fn end_whatever_hangs(self: &Arc<Self>) {
        let steps: [fn(&Handover); 2] = [
            |this| {
                let _ = this.keep_helper();
            },
            Handover::save_once,
        ];
        let (done, all_done) = mpsc::channel::<()>();
        for step in steps {
            let (this, done) = (self.clone(), done.clone());
            let _ = std::thread::Builder::new().spawn(move || {
                let _done = done;
                step(&this);
            });
        }
        drop(done);
        // Nothing is sent: this returns early once no thread has a sender.
        let _ = all_done.recv_timeout(self.last_steps_limit);
        (self.ends.kill)();
    }

    /// Never waits for another save: that one says the same.
    fn save_once(&self) {
        if !self.saving.swap(true, Ordering::SeqCst) {
            (self.ends.save)();
        }
    }

    fn launch(&self) -> io::Result<Child> {
        let files = try_lock(&self.files).and_then(|files| files.clone());
        let (copy, exe) = files.ok_or(io::ErrorKind::NotFound)?;
        helper::launch(&copy, &exe)
    }

    /// Forgets an install that did not get past the hook.
    fn cancel(&self) {
        if let Some((copy, _)) = lock(&self.files).take() {
            helper::discard(&copy);
        }
    }

    /// Starts another helper when the first one is gone too early. Whoever
    /// holds the lock does that already.
    fn keep_helper(&self) -> io::Result<()> {
        let Some(mut helper) = try_lock(&self.helper) else {
            return Ok(());
        };
        let ended = |child: &mut Child| !matches!(child.try_wait(), Ok(None));
        if helper.as_mut().is_some_and(ended) {
            *helper = Some(self.launch()?);
        }
        Ok(())
    }
}

/// None while another thread holds it.
fn try_lock<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn percent(done: u64, total: u64) -> u8 {
    (done.saturating_mul(100) / total.max(1)).min(100) as u8
}

/// What the user reads about a failed check.
fn check_error(e: &Error, proxies: Option<&Proxies>) -> &'static str {
    match e {
        Error::ReleaseNotFound
        | Error::Serialization(_)
        | Error::TargetNotFound(_)
        | Error::TargetsNotFound(_) => UNUSABLE_ANSWER,
        Error::Reqwest(e) if from_json(e) => UNUSABLE_ANSWER,
        Error::Reqwest(e) if e.is_connect() && script_failed(&failed_url(e, proxies), proxies) => {
            SCRIPT_FAILED
        }
        Error::Reqwest(e) if e.is_connect() && uses_proxy(&failed_url(e, proxies), proxies) => {
            PROXY_FAILED
        }
        _ => CHECK_FAILED,
    }
}

fn failed_url(e: &updater_reqwest::Error, proxies: Option<&Proxies>) -> Option<url::Url> {
    let last = proxies.and_then(Proxies::last_connected);
    last.or(e.url().cloned())
}

fn script_failed(url: &Option<url::Url>, proxies: Option<&Proxies>) -> bool {
    url.as_ref()
        .zip(proxies)
        .is_some_and(|(url, p)| p.script_failed(url))
}

fn uses_proxy(url: &Option<url::Url>, proxies: Option<&Proxies>) -> bool {
    url.as_ref()
        .zip(proxies)
        .is_some_and(|(url, p)| p.proxy_for(url).is_some())
}

/// Whether bad JSON is behind `e`. reqwest's `is_decode` does not tell: it is
/// also true for a connection lost halfway through the answer.
fn from_json(e: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(e), |e| e.source()).any(|e| e.is::<serde_json::Error>())
}

/// What the user reads about a failed download.
fn download_error(e: &Error) -> &'static str {
    if bad_signature(e) {
        BAD_SIGNATURE
    } else {
        DOWNLOAD_FAILED
    }
}

/// What the user reads about an install that Perchbar survived.
fn install_error(e: &Error) -> &'static str {
    if bad_signature(e) {
        BAD_SIGNATURE
    } else {
        INSTALL_FAILED
    }
}

fn bad_signature(e: &Error) -> bool {
    matches!(
        e,
        Error::Minisign(_)
            | Error::Base64(_)
            | Error::SignatureUtf8(_)
            | Error::SignedVersionMismatch { .. }
            | Error::MissingSignedVersion
    )
}

/// The whole error for the log. Without the address: GitHub redirects a
/// download to a long one with a temporary signature in it.
fn cause(e: Error) -> String {
    match e {
        Error::Reqwest(e) => describe(&e.without_url()),
        // The plugin keeps the status to itself.
        Error::ReleaseNotFound => "GitHub answered with an error status".to_string(),
        e => describe(&e),
    }
}

/// The running Perchbar.
pub struct AppEnv {
    pub app: AppHandle,
    pub prefs_path: PathBuf,
    pub bridge: Arc<StateBridge>,
    pub strip: Sender<StripEvent>,
    /// See [`Updates::may_act_alone`](crate::update::Updates::may_act_alone).
    pub may_act_alone: bool,
}

impl AppEnv {
    fn pref(&self, get: impl FnOnce(AppPrefs) -> bool) -> bool {
        prefs::is_on(&self.prefs_path, get)
    }
}

impl Env for AppEnv {
    fn now(&self) -> i64 {
        chrono::Utc::now().timestamp()
    }

    fn idle_secs(&self) -> u64 {
        idle_secs()
    }

    fn settings_open(&self) -> bool {
        self.app
            .get_webview_window(settings_window::LABEL)
            .is_some()
    }

    fn may_act_alone(&self) -> bool {
        self.may_act_alone
    }

    fn check_updates(&self) -> bool {
        self.pref(|p| p.check_updates)
    }

    fn auto_update(&self) -> bool {
        self.pref(|p| p.auto_update)
    }

    fn available(&self, version: Option<String>) {
        match &version {
            Some(v) => log::info!("Perchbar {v} is available"),
            None => log::info!("Perchbar is up to date"),
        }
        let _ = self.strip.send(StripEvent::Update(version));
        strip::wake();
    }

    fn notify(&self, notice: Notice) {
        // Any other Perchbar has no link that Windows can open.
        if self.may_act_alone {
            notify::show(&notice);
        }
    }

    fn open_settings(&self) {
        settings_window::open_later(&self.app, Some(FOCUS_UPDATE.to_string()));
    }

    fn changed(&self) {
        self.bridge.notify();
    }
}

/// Seconds since the last mouse or keyboard input. 0 when Windows does not
/// say.
fn idle_secs() -> u64 {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `info` is a valid LASTINPUTINFO with its size filled in.
    if !unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        return 0;
    }
    // SAFETY: takes nothing and cannot fail.
    let now = unsafe { GetTickCount() };
    idle_between(info.dwTime, now)
}

/// Both in milliseconds since Windows started, starting over at 0 every 49.7
/// days. The input can be slightly ahead of the clock; that is not idle.
fn idle_between(last_input: u32, now: u32) -> u64 {
    let ms = now.wrapping_sub(last_input);
    if ms > i32::MAX as u32 {
        return 0;
    }
    u64::from(ms / 1000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::testing::{closed_port, ScriptServer, TestProxy, TestSite, Then, KINDS};
    use crate::proxy::Settings;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn idle_time_survives_the_counter_starting_over() {
        assert_eq!(idle_between(5_000, 605_999), 600);
        assert_eq!(idle_between(u32::MAX - 999, 1_000), 2);
    }

    #[test]
    fn input_just_after_the_clock_was_read_is_not_idle() {
        assert_eq!(idle_between(1_016, 1_000), 0);
        assert_eq!(idle_between(5, u32::MAX), 0);
    }

    /// How often the strip closed, the error was saved and the process would
    /// have ended.
    #[derive(Clone, Default)]
    struct Counts {
        closed: Arc<AtomicUsize>,
        saved: Arc<AtomicUsize>,
        killed: Arc<AtomicUsize>,
    }

    impl Counts {
        /// Closed, saved, killed.
        fn get(&self) -> (usize, usize, usize) {
            let get = |n: &AtomicUsize| n.load(Ordering::SeqCst);
            (get(&self.closed), get(&self.saved), get(&self.killed))
        }

        /// Ends that only count.
        fn ends(&self) -> Ends {
            Ends {
                save: count(&self.saved),
                kill: count(&self.killed),
            }
        }
    }

    fn count(n: &Arc<AtomicUsize>) -> Box<dyn Fn() + Send + Sync> {
        let n = n.clone();
        Box::new(move || {
            n.fetch_add(1, Ordering::SeqCst);
        })
    }

    /// A small program that ends at once stands in for perchbar.exe and the
    /// helper.
    fn handover(dir: &Path) -> (Arc<Handover>, Counts) {
        let counts = Counts::default();
        let handover = Handover::new(count(&counts.closed), counts.ends());
        prepare(&handover, dir);
        (Arc::new(handover), counts)
    }

    fn hang() {
        loop {
            std::thread::park();
        }
    }

    fn wait_for_helper(handover: &Handover) -> u32 {
        let mut helper = lock(&handover.helper);
        let child = helper.as_mut().unwrap();
        child.wait().unwrap();
        child.id()
    }

    fn prepare(handover: &Handover, dir: &Path) {
        let exe = dir.join("perchbar.exe");
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        std::fs::copy(system.join("hostname.exe"), &exe).unwrap();
        handover.prepare(&exe, dir).unwrap();
    }

    fn copy_of(handover: &Handover) -> PathBuf {
        lock(&handover.files).clone().unwrap().0
    }

    #[test]
    fn perchbar_closes_once_a_helper_runs() {
        let dir = tempfile::tempdir().unwrap();
        let (handover, counts) = handover(dir.path());
        handover.before_exit();
        assert_eq!(counts.get(), (1, 0, 0));

        let first = wait_for_helper(&handover);
        handover.keep_helper().unwrap();
        assert_ne!(wait_for_helper(&handover), first, "a new one");
    }

    #[test]
    fn perchbar_stays_when_no_helper_can_start() {
        let dir = tempfile::tempdir().unwrap();
        let (handover, counts) = handover(dir.path());
        std::fs::remove_file(copy_of(&handover)).unwrap();
        let started = AtomicUsize::new(0);
        let result = handover.install(|| {
            handover.before_exit();
            started.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        assert_eq!(result.unwrap_err(), "Cannot prepare the update");
        assert_eq!(started.load(Ordering::SeqCst), 0, "the installer");
        assert_eq!(counts.get(), (0, 0, 0));
    }

    #[test]
    fn perchbar_ends_when_the_installer_did_not_start_after_the_hook() {
        let refused = || Error::Io(io::ErrorKind::PermissionDenied.into());
        let dir = tempfile::tempdir().unwrap();
        let (first, counts) = handover(dir.path());
        let _ = first.install(|| {
            first.before_exit();
            Err(refused())
        });
        assert_eq!(counts.get(), (1, 1, 1));

        let (second, counts) = handover(dir.path());
        let _ = second.install(|| {
            second.before_exit();
            resume_unwind(Box::new("a panic in the plugin"));
        });
        assert_eq!(counts.get(), (1, 1, 1));

        // Before the hook Perchbar goes on.
        let (third, counts) = handover(dir.path());
        let copy = copy_of(&third);
        let result = third.install(|| Err(refused()));
        assert_eq!(result.unwrap_err(), INSTALL_FAILED);
        assert_eq!(counts.get(), (0, 0, 0));
        assert!(!copy.exists());
    }

    #[test]
    fn a_hang_after_the_hook_still_ends_perchbar() {
        let dir = tempfile::tempdir().unwrap();
        let counts = Counts::default();
        let (tx, killed) = mpsc::channel();
        let ends = Ends {
            kill: Box::new(move || {
                let _ = tx.send(());
            }),
            ..counts.ends()
        };
        let mut handover = Handover::new(hang, ends);
        handover.limit = Duration::from_millis(50);
        prepare(&handover, dir.path());
        let handover = Arc::new(handover);
        std::thread::spawn(move || handover.before_exit());
        killed
            .recv_timeout(Duration::from_secs(10))
            .expect("the process ends");
        assert_eq!(counts.get(), (0, 1, 0));
    }

    #[test]
    fn a_save_that_hangs_does_not_stop_the_watchdog() {
        let dir = tempfile::tempdir().unwrap();
        let counts = Counts::default();
        let ends = Ends {
            save: Box::new(hang),
            ..counts.ends()
        };
        let mut handover = Handover::new(|| {}, ends);
        handover.last_steps_limit = Duration::from_millis(500);
        prepare(&handover, dir.path());
        let handover = Arc::new(handover);
        handover.before_exit();
        let first = wait_for_helper(&handover);
        end_in_time(&handover);
        assert_eq!(counts.get(), (0, 0, 1));
        assert_ne!(wait_for_helper(&handover), first, "the other step");
    }

    /// Fails when the watchdog's end does not return.
    fn end_in_time(handover: &Arc<Handover>) {
        let (tx, returned) = mpsc::channel();
        let handover = handover.clone();
        std::thread::spawn(move || {
            handover.end_whatever_hangs();
            let _ = tx.send(());
        });
        returned
            .recv_timeout(Duration::from_secs(10))
            .expect("Perchbar ends in time");
    }

    #[test]
    fn two_ends_save_once() {
        let dir = tempfile::tempdir().unwrap();
        let (handover, counts) = handover(dir.path());
        let _ = handover.install(|| {
            handover.before_exit();
            Err(Error::InvalidUpdaterFormat)
        });
        end_in_time(&handover);
        assert_eq!(counts.get(), (1, 1, 2));
        wait_for_helper(&handover);
    }

    #[test]
    fn the_watchdog_brings_a_dead_helper_back() {
        let dir = tempfile::tempdir().unwrap();
        let (handover, counts) = handover(dir.path());
        handover.before_exit();
        let first = wait_for_helper(&handover);
        end_in_time(&handover);
        assert_ne!(wait_for_helper(&handover), first);
        assert_eq!(counts.get(), (1, 1, 1));
    }

    #[test]
    fn a_helper_lock_that_is_held_is_not_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let (handover, _) = handover(dir.path());
        let busy = lock(&handover.helper);
        let (tx, returned) = mpsc::channel();
        let this = handover.clone();
        std::thread::spawn(move || {
            let _ = this.keep_helper();
            let _ = tx.send(());
        });
        let result = returned.recv_timeout(Duration::from_secs(10));
        drop(busy);
        result.expect("it goes on without the lock");
    }

    #[test]
    fn the_helper_has_time_left_after_a_hang() {
        let left = helper::LIMIT_SECS - (HANDOVER_LIMIT + LAST_STEPS_LIMIT).as_secs();
        assert!(left >= helper::QUIET_SECS + 30, "{left}");
    }

    #[test]
    fn a_cancelled_install_leaves_no_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (handover, _) = handover(dir.path());
        let copy = copy_of(&handover);
        assert!(copy.exists());
        handover.cancel();
        assert!(!copy.parent().unwrap().exists());
        assert!(dir.path().join("perchbar.exe").exists());
    }

    /// The updater of a Perchbar that is older than any release.
    fn updater(proxies: Option<Proxies>) -> tauri_plugin_updater::Updater {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().version = Some("0.0.1".into());
        let plugins = serde_json::json!({ "updater": config["plugins"]["updater"] });
        context.config_mut().plugins = serde_json::from_value(plugins).unwrap();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_updater::Builder::new().build())
            .build(context)
            .unwrap();
        with_proxy(app.updater_builder(), proxies)
            .timeout(CHECK_TIMEOUT)
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn the_check_goes_through_the_proxy() {
        // A website that is not GitHub, so the check ends at the certificate.
        let site = TestSite::start(&["github.com"], "").await;
        let proxy = TestProxy::start(Then::Join(site.addr)).await;
        let proxies = proxy.proxies();
        let e = updater(Some(proxies.clone())).check().await.err().unwrap();
        assert_eq!(proxy.asked(), ["CONNECT github.com:443 HTTP/1.1"]);
        // Nothing else than who asks, as PRIVACY.md says.
        let head = proxy.heads.lock().unwrap()[0].clone();
        let rest: Vec<&str> = head.lines().skip(1).collect();
        assert_eq!(rest[0], "Host: github.com:443");
        assert!(
            rest[1].starts_with("user-agent: tauri-plugin-updater/"),
            "{head}"
        );
        assert_eq!(rest[2..], [""]);
        // 22 is the start of a TLS handshake.
        assert_eq!(*proxy.first_bytes.lock().unwrap(), [22]);
        let text = cause(e);
        assert!(text.contains("certificate"), "{text}");
    }

    #[tokio::test]
    async fn the_check_goes_through_other_kinds_of_proxies() {
        for (kind, line) in &KINDS[1..] {
            let site = TestSite::start(&["github.com"], "").await;
            let proxy = TestProxy::start(Then::Join(site.addr)).await;
            let proxies = proxy.proxies_as(kind);
            let e = updater(Some(proxies)).check().await.err().unwrap();
            assert_eq!(proxy.asked(), [line("github.com")]);
            assert_eq!(*proxy.first_bytes.lock().unwrap(), [22]);
            let text = cause(e);
            assert!(text.contains("certificate"), "{text}");
        }
    }

    #[tokio::test]
    async fn a_proxy_that_cannot_be_reached_is_named() {
        for (kind, _) in KINDS {
            let proxies = Proxies::at(kind, closed_port().await);
            let e = updater(Some(proxies.clone())).check().await.err().unwrap();
            assert_eq!(check_error(&e, Some(&proxies)), PROXY_FAILED, "{kind}");
            assert_eq!(check_error(&e, None), CHECK_FAILED);
        }
        let proxies = Proxies::fixed(&closed_port().await.to_string(), "");
        let e = updater(Some(proxies)).check().await.err().unwrap();
        let except = Proxies::fixed("proxy:1", "github.com");
        assert_eq!(check_error(&e, Some(&except)), CHECK_FAILED);
    }

    #[tokio::test]
    async fn the_check_tries_the_next_proxy_of_a_script() {
        let site = TestSite::start(&["github.com"], "").await;
        let proxy = TestProxy::start(Then::Join(site.addr)).await;
        let says = format!("PROXY {}; PROXY {}", closed_port().await, proxy.addr);
        let proxies = Proxies::of(ScriptServer::says(&says).settings());
        let updater = updater(Some(proxies.clone()));
        let check = || updater.check();
        let e = through_proxies(Some(&proxies), check).await.err().unwrap();
        assert_eq!(proxy.asked(), ["CONNECT github.com:443 HTTP/1.1"]);
        let text = cause(e);
        assert!(text.contains("certificate"), "{text}");
    }

    #[tokio::test]
    async fn the_next_proxy_is_for_the_host_that_failed() {
        let to = "HTTP/1.1 302 Found\r\nLocation: https://release-assets.githubusercontent.com/\r\nContent-Length: 0\r\n\r\n";
        let site = TestSite::start(&HOSTS, to).await;
        let proxy = TestProxy::start(Then::Join(site.addr)).await;
        let server = ScriptServer::start(&format!(
            "function FindProxyForURL(url, host) {{
                if (host == 'github.com') return 'PROXY {0}';
                return 'PROXY {1}; PROXY {0}';
            }}",
            proxy.addr,
            closed_port().await
        ));
        let proxies = Proxies::of(server.settings());
        let client = updater_reqwest::Client::builder()
            .proxy(client_proxy(proxies.clone()))
            .add_root_certificate(updater_reqwest::Certificate::from_der(&site.cert).unwrap())
            .build()
            .unwrap();
        let get = || async { Ok(client.get("https://github.com/").send().await?) };
        // It redirects for ever, until reqwest stops.
        let result = through_proxies(Some(&proxies), get).await;
        assert!(result.is_err());
        let last = proxy.asked().pop();
        let assets = "CONNECT release-assets.githubusercontent.com:443 HTTP/1.1";
        assert_eq!(last.as_deref(), Some(assets));
    }

    #[tokio::test]
    async fn a_failed_script_is_named() {
        let server = ScriptServer::answering("404 Not Found", "", Duration::ZERO);
        let settings = Settings {
            servers: closed_port().await.to_string(),
            ..server.settings()
        };
        let proxies = Proxies::of(settings);
        let e = updater(Some(proxies.clone())).check().await.err().unwrap();
        assert_eq!(check_error(&e, Some(&proxies)), SCRIPT_FAILED);
    }

    /// Checks and downloads the newest release from GitHub. Installs nothing.
    #[tokio::test]
    #[ignore = "uses the network"]
    async fn the_download_goes_through_the_proxy_too() {
        for (kind, line) in KINDS {
            let proxy = TestProxy::start(Then::JoinAsked).await;
            let update = updater(Some(proxy.proxies_as(kind))).check().await.unwrap();
            let update = update.expect("a newer version");
            let checked = proxy.asked().len();
            let bytes = update.download(|_, _| {}, || {}).await.unwrap();
            assert!(bytes.len() > 1_000_000, "{}", bytes.len());
            let asked = proxy.asked();
            assert_eq!(asked[0], line("github.com"));
            assert_eq!(asked[checked], line("github.com"));
            assert!(
                asked.len() >= checked + 2,
                "the download servers: {asked:?}"
            );
        }
    }

    /// Wraps an error the way reqwest does.
    #[derive(Debug, thiserror::Error)]
    #[error("error decoding response body")]
    struct Decoding<E: std::error::Error + 'static>(#[source] E);

    fn bad_json() -> serde_json::Error {
        serde_json::from_str::<u8>("<html>").unwrap_err()
    }

    #[test]
    fn an_unusable_answer_is_not_a_failed_connection() {
        for e in [
            // What the plugin makes of a status such as 404.
            Error::ReleaseNotFound,
            Error::Serialization(bad_json()),
            Error::TargetNotFound("windows-aarch64".into()),
            Error::TargetsNotFound(vec!["windows-aarch64".into()]),
        ] {
            assert_eq!(check_error(&e, None), UNUSABLE_ANSWER, "{e}");
        }
        let offline = Error::Io(std::io::ErrorKind::TimedOut.into());
        assert_eq!(check_error(&offline, None), CHECK_FAILED);
    }

    #[test]
    fn bad_json_is_told_from_a_lost_connection() {
        assert!(from_json(&Decoding(bad_json())));
        // reqwest calls a connection lost halfway a decoding error as well.
        let lost = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        assert!(!from_json(&Decoding(lost)));
    }

    #[test]
    fn the_log_says_what_a_missing_release_means() {
        assert!(cause(Error::ReleaseNotFound).contains("status"));
        let e = Error::Network("Download request failed with status: 404 Not Found".into());
        assert!(cause(e).contains("404"));
    }

    #[test]
    fn percent_stays_within_bounds() {
        assert_eq!(percent(0, 200), 0);
        assert_eq!(percent(85, 200), 42);
        assert_eq!(percent(200, 200), 100);
        // A server that sends more than it said, or says 0.
        assert_eq!(percent(300, 200), 100);
        assert_eq!(percent(5, 0), 100);
    }

    #[test]
    fn a_bad_signature_is_not_a_failed_download() {
        let mismatch = Error::SignedVersionMismatch {
            signed: "0.4.0".into(),
            announced: "0.5.0".into(),
        };
        for e in [
            mismatch,
            Error::MissingSignedVersion,
            Error::SignatureUtf8("x".into()),
            Error::Minisign(minisign_verify::Error::InvalidSignature),
            Error::Base64(base64::DecodeError::InvalidLength(1)),
        ] {
            assert_eq!(download_error(&e), BAD_SIGNATURE, "{e}");
            assert_eq!(install_error(&e), BAD_SIGNATURE, "{e}");
        }
        assert_eq!(install_error(&Error::InvalidUpdaterFormat), INSTALL_FAILED);
        let network = Error::Network("status: 404".into());
        assert_eq!(download_error(&network), DOWNLOAD_FAILED);
    }
}
