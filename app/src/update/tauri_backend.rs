//! The parts of updating that need Tauri and Windows: the updater plugin
//! behind [`Backend`], and the running app behind [`Env`].

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tauri::{AppHandle, Manager};
use tauri_plugin_updater::{Error, Update, UpdaterExt};

use crate::prefs::{self, AppPrefs};
use crate::sandbox::describe;
use crate::settings_window::{self, StateBridge, FOCUS_UPDATE};
use crate::strip::{self, StripEvent};
use crate::update::{Backend, Env, Found, Fut, Notice};

const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);

const CHECK_FAILED: &str = "Cannot reach GitHub to check for updates";
const UNUSABLE_ANSWER: &str = "GitHub gave no usable answer. Try again later";
const DOWNLOAD_FAILED: &str = "The download failed";
const BAD_SIGNATURE: &str = "The update is not signed by Perchbar and was not installed";

/// Tauri's updater. It takes the address and the public key from
/// `tauri.conf.json`; its plugin must be registered.
pub struct TauriBackend {
    app: AppHandle,
    /// What the last good check found. Never held while waiting.
    found: Mutex<Option<Update>>,
}

impl TauriBackend {
    pub fn new(app: AppHandle) -> TauriBackend {
        TauriBackend {
            app,
            found: Mutex::new(None),
        }
    }

    fn lock_found(&self) -> MutexGuard<'_, Option<Update>> {
        self.found.lock().unwrap_or_else(|p| p.into_inner())
    }

    async fn ask(&self) -> Result<Option<Update>, Error> {
        let updater = self.app.updater_builder().timeout(CHECK_TIMEOUT).build()?;
        updater.check().await
    }
}

impl Backend for TauriBackend {
    fn check(&self) -> Fut<'_, Option<Found>> {
        Box::pin(async {
            let update = self.ask().await.map_err(|e| {
                let text = check_error(&e);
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
            let mut done = 0u64;
            let mut last = None;
            let on_chunk = |len: usize, total: Option<u64>| {
                done += len as u64;
                let now = total.map(|total| percent(done, total));
                if let Some(p) = now.filter(|_| now != last) {
                    last = now;
                    progress(p);
                }
            };
            update.download(on_chunk, || {}).await.map_err(|e| {
                let text = download_error(&e);
                log::warn!("cannot download {}: {}", update.version, cause(e));
                text.to_string()
            })
        })
    }

    fn install(&self, _bytes: &[u8]) -> Result<(), String> {
        Err("Not available yet".to_string())
    }
}

fn percent(done: u64, total: u64) -> u8 {
    (done.saturating_mul(100) / total.max(1)).min(100) as u8
}

/// What the user reads about a failed check.
fn check_error(e: &Error) -> &'static str {
    match e {
        Error::ReleaseNotFound
        | Error::Serialization(_)
        | Error::TargetNotFound(_)
        | Error::TargetsNotFound(_) => UNUSABLE_ANSWER,
        Error::Reqwest(e) if from_json(e) => UNUSABLE_ANSWER,
        _ => CHECK_FAILED,
    }
}

/// Whether bad JSON is behind `e`. reqwest's `is_decode` does not tell: it is
/// also true for a connection lost halfway through the answer.
fn from_json(e: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(e), |e| e.source()).any(|e| e.is::<serde_json::Error>())
}

/// What the user reads about a failed download.
fn download_error(e: &Error) -> &'static str {
    match e {
        Error::Minisign(_)
        | Error::Base64(_)
        | Error::SignatureUtf8(_)
        | Error::SignedVersionMismatch { .. }
        | Error::MissingSignedVersion => BAD_SIGNATURE,
        _ => DOWNLOAD_FAILED,
    }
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
}

impl AppEnv {
    /// Off while `app.json` cannot be read: it may say off.
    fn pref(&self, get: impl FnOnce(AppPrefs) -> bool) -> bool {
        prefs::load(&self.prefs_path).is_some_and(get)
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
        log::info!("to announce: {notice:?}");
    }

    fn open_settings(&self) {
        let app = self.app.clone();
        let focus = Some(FOCUS_UPDATE.to_string());
        let queued = self
            .app
            .run_on_main_thread(move || settings_window::open(&app, focus));
        if let Err(e) = queued {
            log::warn!("cannot open the settings window: {e}");
        }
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
            assert_eq!(check_error(&e), UNUSABLE_ANSWER, "{e}");
        }
        let offline = Error::Io(std::io::ErrorKind::TimedOut.into());
        assert_eq!(check_error(&offline), CHECK_FAILED);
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
        }
        let network = Error::Network("status: 404".into());
        assert_eq!(download_error(&network), DOWNLOAD_FAILED);
    }
}
