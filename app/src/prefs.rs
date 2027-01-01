//! App preferences (`app.json`) and the Start with Windows registration.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};

use crate::strip::placement::{Place, Side};

/// Largest `edge_offset`, in DIPs.
pub const EDGE_OFFSET_MAX: u32 = 2000;

/// Preferences of the app itself, as opposed to its widgets. A field added
/// later needs a serde default: a file that does not load counts as a first
/// run, which turns Start with Windows back on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPrefs {
    pub autostart: bool,
    /// Which end of the taskbar the strip sits at.
    #[serde(default, deserialize_with = "lenient_side")]
    pub side: Side,
    /// Extra room to leave at that end, in DIPs.
    #[serde(default, deserialize_with = "lenient_offset")]
    pub edge_offset: u32,
    /// Dots under a widget or group that rotates.
    #[serde(default = "on", deserialize_with = "lenient_on")]
    pub show_dots: bool,
    /// Look for a new version once a day.
    #[serde(default = "on", deserialize_with = "lenient_on")]
    pub check_updates: bool,
    /// Install it without asking. Never on without `check_updates`.
    #[serde(default, deserialize_with = "lenient_auto_update")]
    pub auto_update: bool,
}

fn on() -> bool {
    true
}

impl AppPrefs {
    /// The defaults, with Start with Windows as given.
    pub fn new(autostart: bool) -> AppPrefs {
        AppPrefs {
            autostart,
            side: Side::default(),
            edge_offset: 0,
            show_dots: true,
            check_updates: true,
            auto_update: false,
        }
    }

    pub fn place(&self) -> Place {
        Place {
            side: self.side,
            offset: self.edge_offset,
        }
    }
}

/// An unknown side counts as the default, for the same reason as below.
fn lenient_side<'de, D: Deserializer<'de>>(d: D) -> Result<Side, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

/// Anything but a whole number counts as 0, so a bad value never makes the
/// whole file unreadable. Values over the maximum become the maximum.
fn lenient_offset<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let n = serde_json::Value::deserialize(d)?.as_u64().unwrap_or(0);
    Ok(n.min(EDGE_OFFSET_MAX.into()) as u32)
}

/// Anything but true or false counts as on, the default.
fn lenient_on<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_bool().unwrap_or(true))
}

fn lenient_auto_update<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_bool().unwrap_or(false))
}

/// Reads `app.json`. None when it is missing or corrupt.
pub fn load(path: &Path) -> Option<AppPrefs> {
    let text = std::fs::read_to_string(path).ok()?;
    let json = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut prefs: AppPrefs = serde_json::from_str(json).ok()?;
    prefs.auto_update &= prefs.check_updates;
    Some(prefs)
}

/// Whether a preference is on. Off while `app.json` cannot be read: it may say
/// off.
pub fn is_on(path: &Path, get: impl FnOnce(AppPrefs) -> bool) -> bool {
    load(path).is_some_and(get)
}

/// Writes `<path>.tmp` next to the target, then renames it over the target.
pub fn save(path: &Path, prefs: &AppPrefs) -> io::Result<()> {
    let json = serde_json::to_string_pretty(prefs).map_err(io::Error::other)?;
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

/// Why the user cannot change Start with Windows from Perchbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AutostartNote {
    /// Turned off in Windows' own startup settings.
    OffInWindows,
    /// Decided by a company policy.
    Managed,
}

/// Start with Windows.
pub trait Autostart {
    /// True when Perchbar is registered for this exe and Windows has not
    /// turned it off.
    fn enabled(&self) -> bool;
    fn set(&self, on: bool) -> io::Result<()>;
    /// `enabled`, and why the user cannot change it, if so. One question, so
    /// the two always belong together.
    fn state(&self) -> (bool, Option<AutostartNote>) {
        (self.enabled(), None)
    }
}

/// How this copy of Perchbar starts with Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registration {
    /// Not at all: dev and test runs.
    None,
    /// The `Run` key: the GitHub version.
    RunKey,
    /// The startup task in the package: the Store version.
    StartupTask,
}

impl Registration {
    pub fn pick(dev_mode: bool, packaged: bool) -> Registration {
        match (dev_mode, packaged) {
            (true, _) => Registration::None,
            (false, true) => Registration::StartupTask,
            (false, false) => Registration::RunKey,
        }
    }
}

/// Reports off and ignores `set`. Used for dev and test runs, so they never
/// touch the real Run key.
pub struct NoAutostart;

impl Autostart for NoAutostart {
    fn enabled(&self) -> bool {
        false
    }
    fn set(&self, _on: bool) -> io::Result<()> {
        Ok(())
    }
}

/// Applies the Start with Windows policy at launch and returns the prefs in
/// effect. First run (no usable `app.json`) turns autostart on; a user's off
/// stays off; an on whose registration is missing or points at another exe
/// (a moved portable exe) is rewritten. Registry failures are only logged.
pub fn startup(prefs_path: &Path, autostart: &dyn Autostart, exe: &Path) -> AppPrefs {
    match load(prefs_path) {
        None => {
            let prefs = AppPrefs::new(true);
            apply_on(autostart, exe);
            if let Err(e) = save(prefs_path, &prefs) {
                log::warn!("cannot save {}: {e}", prefs_path.display());
            }
            prefs
        }
        Some(prefs) => {
            if prefs.autostart && !autostart.enabled() {
                apply_on(autostart, exe);
            }
            prefs
        }
    }
}

fn apply_on(autostart: &dyn Autostart, exe: &Path) {
    if let Err(e) = autostart.set(true) {
        log::warn!(
            "cannot register {} to start with Windows: {e}",
            exe.display()
        );
    }
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const VALUE_NAME: &str = "Perchbar";

/// Start with Windows through `HKCU\...\Run`. Kept thin: the policy lives in
/// `startup`, and tests never touch the real registry.
pub struct RegistryAutostart {
    pub exe: PathBuf,
}

/// The Run value is the exe path in quotes.
fn run_data(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// Compares a stored Run value with the exe: case-insensitive, ignoring the
/// surrounding quotes.
fn same_exe(stored: &str, exe: &Path) -> bool {
    let stored = stored.trim().trim_matches('"');
    stored.eq_ignore_ascii_case(&exe.to_string_lossy())
}

/// Windows' Startup Apps page writes a binary value whose first byte is odd
/// (0x03) when the user turned the entry off.
fn approved_is_off(data: &[u8]) -> bool {
    data.first().is_some_and(|b| b & 1 == 1)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

impl RegistryAutostart {
    fn read_run(&self) -> Option<String> {
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

        let key = wide(RUN_KEY);
        let name = wide(VALUE_NAME);
        let mut buf = vec![0u16; 2048];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: NUL-terminated names; `buf` is `bytes` bytes long.
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if rc.0 != 0 {
            return None;
        }
        let units = (bytes as usize / 2).min(buf.len());
        let text = String::from_utf16_lossy(&buf[..units]);
        Some(text.trim_end_matches('\0').to_string())
    }

    /// Missing value or a read failure counts as not disabled.
    fn user_disabled(&self) -> bool {
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::{
            RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY,
        };

        let key = wide(APPROVED_KEY);
        let name = wide(VALUE_NAME);
        let mut buf = [0u8; 64];
        let mut bytes = buf.len() as u32;
        // SAFETY: NUL-terminated names; `buf` is `bytes` bytes long.
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_BINARY,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        // ERROR_MORE_DATA (234) still filled the first bytes.
        if rc.0 != 0 && rc.0 != 234 {
            return false;
        }
        approved_is_off(&buf[..(bytes as usize).min(buf.len())])
    }
}

impl Autostart for RegistryAutostart {
    fn enabled(&self) -> bool {
        match self.read_run() {
            Some(stored) => same_exe(&stored, &self.exe) && !self.user_disabled(),
            None => false,
        }
    }

    fn set(&self, on: bool) -> io::Result<()> {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
        use windows::Win32::System::Registry::{
            RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
        };

        let key = wide(RUN_KEY);
        let name = wide(VALUE_NAME);
        if on {
            let data = wide(&run_data(&self.exe));
            // SAFETY: NUL-terminated strings; the size counts the bytes of `data`.
            let rc = unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    PCWSTR(key.as_ptr()),
                    PCWSTR(name.as_ptr()),
                    REG_SZ.0,
                    Some(data.as_ptr().cast()),
                    (data.len() * 2) as u32,
                )
            };
            if rc != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(rc.0 as i32));
            }
        } else {
            // SAFETY: NUL-terminated names. Only the Perchbar value is removed.
            let rc = unsafe {
                RegDeleteKeyValueW(
                    HKEY_CURRENT_USER,
                    PCWSTR(key.as_ptr()),
                    PCWSTR(name.as_ptr()),
                )
            };
            if rc != ERROR_SUCCESS && rc != ERROR_FILE_NOT_FOUND {
                return Err(io::Error::from_raw_os_error(rc.0 as i32));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// An in-memory Run value.
    struct Fake {
        /// The exe the fake Run value points at, if any.
        registered: RefCell<Option<PathBuf>>,
        current: PathBuf,
        calls: RefCell<Vec<bool>>,
    }

    impl Fake {
        fn new(registered: Option<&str>) -> Self {
            Fake {
                registered: RefCell::new(registered.map(PathBuf::from)),
                current: exe(),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl Autostart for Fake {
        fn enabled(&self) -> bool {
            self.registered.borrow().as_deref() == Some(self.current.as_path())
        }
        fn set(&self, on: bool) -> io::Result<()> {
            self.calls.borrow_mut().push(on);
            *self.registered.borrow_mut() = on.then(|| self.current.clone());
            Ok(())
        }
    }

    fn exe() -> PathBuf {
        PathBuf::from(r"C:\apps\perchbar.exe")
    }

    fn prefs(autostart: bool) -> AppPrefs {
        AppPrefs::new(autostart)
    }

    #[test]
    fn side_is_read_and_an_unknown_one_is_the_tray() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        for (json, side) in [
            ("\"left\"", Side::Left),
            ("\"up\"", Side::Tray),
            ("3", Side::Tray),
        ] {
            let json = format!(r#"{{"autostart": false, "side": {json}}}"#);
            std::fs::write(&path, json).unwrap();
            let got = load(&path).unwrap();
            assert_eq!((got.autostart, got.side), (false, side));
        }
    }

    #[test]
    fn dots_are_on_unless_the_file_says_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        for (json, on) in [
            // As before this setting.
            ("", true),
            (r#", "showDots": true"#, true),
            (r#", "showDots": false"#, false),
            (r#", "showDots": "no""#, true),
            (r#", "showDots": null"#, true),
        ] {
            let text = format!(r#"{{"autostart": false, "side": "left"{json}}}"#);
            std::fs::write(&path, text).unwrap();
            let got = load(&path).unwrap();
            assert_eq!((got.autostart, got.side), (false, Side::Left), "{json}");
            assert_eq!(got.show_dots, on, "{json}");
            save(&path, &got).unwrap();
            assert_eq!(load(&path), Some(got), "{json}");
        }
    }

    #[test]
    fn prefs_from_0_2_0_keep_autostart_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        std::fs::write(&path, r#"{"autostart": false}"#).unwrap();
        let fake = Fake::new(None);
        assert_eq!(startup(&path, &fake, &exe()), prefs(false));
        assert!(fake.calls.borrow().is_empty());
    }

    #[test]
    fn edge_offset_is_kept_within_its_maximum() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        std::fs::write(&path, r#"{"autostart": true, "edgeOffset": 120}"#).unwrap();
        assert_eq!(load(&path).unwrap().edge_offset, 120);
        std::fs::write(&path, r#"{"autostart": true, "edgeOffset": 9999}"#).unwrap();
        assert_eq!(load(&path).unwrap().edge_offset, EDGE_OFFSET_MAX);
    }

    #[test]
    fn bad_edge_offset_does_not_count_as_a_first_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        for bad in ["-5", "1.5", "\"10\"", "null"] {
            let json = format!(r#"{{"autostart": false, "edgeOffset": {bad}}}"#);
            std::fs::write(&path, json).unwrap();
            assert_eq!(load(&path), Some(prefs(false)), "{bad}");
        }
    }

    #[test]
    fn update_settings_have_safe_defaults() {
        assert!(!AppPrefs::new(true).auto_update);
        for json in [
            r#"{"autostart":false}"#,
            // As 0.3.0 wrote it.
            r#"{"autostart":false,"side":"left","edgeOffset":12}"#,
            r#"{"autostart":false,"checkUpdates":true,"autoUpdate":"true"}"#,
            r#"{"autostart":false,"checkUpdates":true,"autoUpdate":null}"#,
            r#"{"autostart":false,"checkUpdates":"x","autoUpdate":7}"#,
        ] {
            let p: AppPrefs = serde_json::from_str(json).unwrap();
            assert!(!p.autostart);
            assert!(p.check_updates);
            assert!(!p.auto_update);
        }
    }

    #[test]
    fn automatic_reads_as_off_without_the_daily_check() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        let json = r#"{"autostart":false,"checkUpdates":false,"autoUpdate":true}"#;
        std::fs::write(&path, json).unwrap();
        let p = load(&path).unwrap();
        assert!(!p.check_updates);
        assert!(!p.auto_update);
    }

    #[test]
    fn first_run_turns_autostart_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        let fake = Fake::new(None);
        let got = startup(&path, &fake, &exe());
        assert_eq!(got, prefs(true));
        assert_eq!(*fake.calls.borrow(), vec![true]);
        assert_eq!(load(&path), Some(prefs(true)));
    }

    #[test]
    fn user_off_is_respected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        save(&path, &prefs(false)).unwrap();
        let fake = Fake::new(Some(r"D:\old\perchbar.exe"));
        let got = startup(&path, &fake, &exe());
        assert!(!got.autostart);
        assert!(fake.calls.borrow().is_empty());
    }

    #[test]
    fn only_a_package_uses_the_startup_task() {
        assert_eq!(Registration::pick(false, false), Registration::RunKey);
        assert_eq!(Registration::pick(false, true), Registration::StartupTask);
        assert_eq!(Registration::pick(true, false), Registration::None);
        assert_eq!(Registration::pick(true, true), Registration::None);
    }

    #[test]
    fn off_in_prefs_never_asks_windows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        save(&path, &prefs(false)).unwrap();
        let fake = Fake::new(None);
        assert_eq!(startup(&path, &fake, &exe()), prefs(false));
        assert!(fake.calls.borrow().is_empty());
    }

    /// Off, and Windows refuses to turn it on.
    struct Refusing;

    impl Autostart for Refusing {
        fn enabled(&self) -> bool {
            false
        }
        fn set(&self, _on: bool) -> io::Result<()> {
            Err(io::Error::other("turned off in Windows"))
        }
    }

    #[test]
    fn a_refused_registration_keeps_the_choice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        save(&path, &prefs(true)).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert_eq!(startup(&path, &Refusing, &exe()), prefs(true));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn moved_exe_is_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        save(&path, &prefs(true)).unwrap();
        let fake = Fake::new(Some(r"D:\old\perchbar.exe"));
        startup(&path, &fake, &exe());
        assert_eq!(*fake.calls.borrow(), vec![true]);
        assert!(fake.enabled());
    }

    #[test]
    fn matching_registration_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        save(&path, &prefs(true)).unwrap();
        let fake = Fake::new(Some(r"C:\apps\perchbar.exe"));
        startup(&path, &fake, &exe());
        assert!(fake.calls.borrow().is_empty());
    }

    #[test]
    fn corrupt_prefs_count_as_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(load(&path), None);
        let fake = Fake::new(None);
        let got = startup(&path, &fake, &exe());
        assert!(got.autostart);
        assert_eq!(*fake.calls.borrow(), vec![true]);
        assert_eq!(load(&path), Some(prefs(true)));
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        std::fs::write(&path, r#"{"autostart": true, "future": 1}"#).unwrap();
        assert_eq!(load(&path), Some(prefs(true)));
    }

    #[test]
    fn run_value_helpers() {
        let exe = Path::new(r"C:\Apps\Perchbar.exe");
        assert_eq!(run_data(exe), r#""C:\Apps\Perchbar.exe""#);
        assert!(same_exe(r#""c:\apps\perchbar.EXE""#, exe));
        assert!(same_exe(r"C:\Apps\Perchbar.exe", exe));
        assert!(!same_exe(r#""D:\Apps\Perchbar.exe""#, exe));
        assert!(approved_is_off(&[0x03, 0, 0]));
        assert!(approved_is_off(&[0x01]));
        assert!(!approved_is_off(&[0x02, 0, 0]));
        assert!(!approved_is_off(&[]));
    }
}
