//! The permissions the user approved per widget (`approvals.json` and
//! `approved-folders.json`) and the folders of local widgets (`local.json`).
//!
//! An approval is for one folder. Which one, and whether that widget may see
//! what is playing, the battery of devices or how busy the PC is, is in a file
//! of its own: Perchbar 0.5.0 and older set the
//! whole `approvals.json` aside when there is a field in it that they do not
//! know.
//!
//! A widget runs only with permissions the user approved. One whose manifest
//! asks for more than its approval is registered blocked until the user
//! reviews the new permissions.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};

use crate::manifest::{Manifest, Permissions};
use crate::paths::{APPROVALS_FILE, APPROVED_FOLDERS_FILE};
use crate::scheduler::WidgetEntry;
use crate::setup::{self, Loaded};

/// Why a widget whose permissions grew does not run.
pub const REVIEW_REASON: &str = "Waiting for permission review";

/// Local widget folders by widget id. Paths are absolute.
pub type LocalFolders = BTreeMap<String, PathBuf>;

fn host_in(host: &str, list: &[String]) -> bool {
    list.iter().any(|h| h.eq_ignore_ascii_case(host))
}

/// Whether everything in `asked` is in `approved`. Hosts are compared ASCII
/// case-insensitively.
pub fn is_within(asked: &Permissions, approved: &Permissions) -> bool {
    asked.network.iter().all(|h| host_in(h, &approved.network))
        && (approved.media || !asked.media)
        && (approved.battery || !asked.battery)
        && (approved.load || !asked.load)
}

/// What `asked` has that `approved` does not.
pub fn added(asked: &Permissions, approved: &Permissions) -> Permissions {
    Permissions {
        network: asked
            .network
            .iter()
            .filter(|h| !host_in(h, &approved.network))
            .cloned()
            .collect(),
        media: asked.media && !approved.media,
        battery: asked.battery && !approved.battery,
        load: asked.load && !approved.load,
    }
}

/// The scheduler entry for a widget given its approval. Within the approval
/// it runs with what its manifest asks (never more than approved);
/// otherwise it is blocked and keeps only the old approval. A widget that
/// asks for nothing is within any approval, even none.
pub fn entry(manifest: Arc<Manifest>, dir: PathBuf, approved: Option<&Permissions>) -> WidgetEntry {
    let approved = approved.cloned().unwrap_or_default();
    if is_within(&manifest.permissions, &approved) {
        WidgetEntry {
            approved: manifest.permissions.clone(),
            manifest,
            dir,
            blocked: None,
        }
    } else {
        WidgetEntry {
            approved,
            manifest,
            dir,
            blocked: Some(REVIEW_REASON.to_string()),
        }
    }
}

/// What `approvals.json` holds for a widget. Never anything else, see the
/// start of this module.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Websites {
    #[serde(default)]
    network: Vec<String>,
    /// From Perchbar 0.4.0 and older, see `manifest::Permissions`.
    #[serde(default, rename = "files", skip_serializing)]
    _files: IgnoredAny,
    #[serde(default, rename = "sources", skip_serializing)]
    _sources: IgnoredAny,
}

/// What `approved-folders.json` holds for a widget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Given {
    /// The folder the approval was given to, from the data folder when it is
    /// in there. None when nobody knows: then it counts for no folder.
    folder: Option<PathBuf>,
    /// Whether that widget may see what is playing.
    #[serde(default)]
    media: bool,
    /// Whether it may see the battery of Bluetooth devices. Perchbar 0.6.0
    /// drops this when it saves the file. Someone's own widget then waits for
    /// review; the one of Perchbar gets it back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    battery: bool,
    /// Whether it may see how busy the PC is. Perchbar 0.7.0 drops this, as
    /// 0.6.0 does with the one above.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    load: bool,
}

/// The approved permissions per widget id.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Approvals {
    data_dir: PathBuf,
    /// Every widget with an approval, also one for no websites.
    websites: BTreeMap<String, Websites>,
    /// The folders of those approvals. An id that is not in `websites`
    /// counts for nothing: Perchbar 0.5.0 removed that widget. One that is
    /// only in `websites` was approved by 0.5.0 or older.
    given: BTreeMap<String, Given>,
    /// There was a file with folders, but it is damaged, gone or cannot be
    /// read. So an approval without a folder need not be one of 0.5.0 or
    /// older.
    folders_lost: bool,
    /// Files that could not be read: they are never overwritten.
    websites_unreadable: bool,
    given_unreadable: bool,
}

/// A file that says that this data folder has had an `approved-folders.json`.
/// Without it, one that is gone looks like an update from 0.5.0, and then an
/// approval would go to the folder that has the id now.
const FOLDERS_MARK: &str = "approved-folders.known";

fn mark_folders_known(data_dir: &Path) {
    let path = data_dir.join(FOLDERS_MARK);
    if path.exists() {
        return;
    }
    if let Err(e) = std::fs::write(&path, "") {
        log::warn!("cannot write {}: {e}", path.display());
    }
}

/// Whether there has been an `approved-folders.json`: the mark is there, or a
/// damaged one that was moved aside.
fn had_folders(data_dir: &Path) -> bool {
    let moved = format!("{APPROVED_FOLDERS_FILE}.bak-");
    std::fs::read_dir(data_dir).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            let name = e.file_name();
            name == FOLDERS_MARK || name.to_string_lossy().starts_with(&moved)
        })
    })
}

/// The file with `T`, and whether it could not be read.
fn load_or_default<T: DeserializeOwned + Default>(path: &Path) -> (T, bool) {
    match read_json(path) {
        Ok(value) => (value, false),
        Err(e) => {
            log::warn!(
                "cannot read {}: {e}; approvals will not be saved",
                path.display()
            );
            (T::default(), true)
        }
    }
}

impl Approvals {
    /// Reads both files. A missing one gives none; a corrupt one is moved
    /// aside, so what it approved waits for review again. A file that cannot
    /// be read (or moved aside) gives none and is never saved over.
    pub fn load(data_dir: &Path) -> Approvals {
        let (websites, websites_unreadable) = load_or_default(&data_dir.join(APPROVALS_FILE));
        let given_path = data_dir.join(APPROVED_FOLDERS_FILE);
        let was_there = given_path.exists();
        if was_there {
            mark_folders_known(data_dir);
        }
        // This moves a damaged one aside.
        let (given, given_unreadable) = load_or_default(&given_path);
        let gone = !given_path.exists();
        let folders_lost = given_unreadable || (gone && (was_there || had_folders(data_dir)));
        Approvals {
            data_dir: data_dir.to_path_buf(),
            websites,
            given,
            folders_lost,
            websites_unreadable,
            given_unreadable,
        }
    }

    /// The file that could not be read at startup, if any.
    pub fn unreadable(&self) -> Option<&'static str> {
        if self.websites_unreadable {
            Some(APPROVALS_FILE)
        } else if self.given_unreadable {
            Some(APPROVED_FOLDERS_FILE)
        } else {
            None
        }
    }

    /// Writes the files that changed since `prev`. When one fails, the ones
    /// before it are put back. A file that could not be read is never
    /// written, and then neither is the other one.
    pub fn save(&self, data_dir: &Path, prev: &Approvals) -> io::Result<()> {
        let websites_path = data_dir.join(APPROVALS_FILE);
        let given_path = data_dir.join(APPROVED_FOLDERS_FILE);
        let websites_changed = self.websites != prev.websites;
        let given_changed = self.given != prev.given;
        if !websites_changed && !given_changed {
            return Ok(());
        }
        if self.websites_unreadable {
            return Err(unreadable_error(&websites_path));
        }
        if self.given_unreadable {
            return Err(unreadable_error(&given_path));
        }
        if websites_changed {
            write_json(&websites_path, &self.websites)?;
        }
        if given_changed {
            if let Err(e) = write_json(&given_path, &self.given) {
                if websites_changed {
                    if let Err(e) = write_json(&websites_path, &prev.websites) {
                        log::warn!("cannot restore {}: {e}", websites_path.display());
                    }
                }
                return Err(e);
            }
            mark_folders_known(data_dir);
        }
        Ok(())
    }

    /// How a folder is written down. One in the data folder is kept from
    /// there, so it is still the same one when that folder moves.
    fn named(&self, dir: &Path) -> PathBuf {
        dir.strip_prefix(&self.data_dir)
            .unwrap_or(dir)
            .to_path_buf()
    }

    fn is_given_to(&self, given: &Given, dir: &Path) -> bool {
        // Windows does not care about upper and lower case.
        let text = |p: &Path| p.to_string_lossy().to_lowercase();
        let folder = given.folder.as_deref();
        folder.is_some_and(|f| text(f) == text(&self.named(dir)))
    }

    /// What the widget in `dir` may do. An approval that was given to
    /// another folder is none. One of 0.5.0 or older has no folder; it is for
    /// websites only.
    pub fn get(&self, id: &str, dir: &Path) -> Option<Permissions> {
        let network = self.websites.get(id)?.network.clone();
        match self.given.get(id) {
            None if self.folders_lost => None,
            None => Some(Permissions {
                network,
                ..Permissions::default()
            }),
            Some(given) => self.is_given_to(given, dir).then_some(Permissions {
                network,
                media: given.media,
                battery: given.battery,
                load: given.load,
            }),
        }
    }

    /// Writes down the folder of every approval of 0.5.0 or older: for a
    /// local widget the one in `local`, also while it is missing, and else
    /// the one in `installed`. Without a folder, without the list of local
    /// widgets, or when the file with folders was lost, nobody knows which one it was: then it counts for none until
    /// a local widget turns out to have that id.
    pub fn settle(&mut self, local: Option<&LocalFolders>, installed: &Loaded) {
        if !self.websites_unreadable {
            self.given.retain(|id, _| self.websites.contains_key(id));
        }
        for id in self.websites.keys() {
            let known = self.given.get(id);
            if known.is_some_and(|g| g.folder.is_some()) {
                continue;
            }
            let own = local.and_then(|l| l.get(id));
            let other = || {
                let (_, dir) = installed.get(id)?;
                setup::was_used_by_0_5_0(id, dir).then_some(dir)
            };
            let dir = match (own, known, local) {
                (Some(own), _, _) => Some(own),
                (None, None, Some(_)) if !self.folders_lost => other(),
                _ => None,
            };
            let given = Given {
                folder: dir.map(|d| self.named(d)),
                media: false,
                battery: false,
                load: false,
            };
            self.given.insert(id.clone(), given);
        }
    }

    /// Approves `permissions` for the widget in `dir`, and for no other.
    pub fn set(&mut self, id: &str, dir: &Path, permissions: Permissions) {
        let websites = Websites {
            network: permissions.network,
            _files: IgnoredAny,
            _sources: IgnoredAny,
        };
        self.websites.insert(id.to_string(), websites);
        let given = Given {
            folder: Some(self.named(dir)),
            media: permissions.media,
            battery: permissions.battery,
            load: permissions.load,
        };
        self.given.insert(id.to_string(), given);
    }

    pub fn remove(&mut self, id: &str) {
        self.websites.remove(id);
        self.given.remove(id);
    }
}

fn unreadable_error(path: &Path) -> io::Error {
    io::Error::other(format!(
        "{} could not be read at startup, so it is not overwritten",
        path.display()
    ))
}

/// Reads `local.json`. Entries that are not absolute paths are dropped.
/// An error means the file exists but cannot be read, or is damaged; it must
/// not be saved over. A damaged one stays where it is: without it nobody
/// knows which ids, and which approvals, are of local widgets.
pub fn load_local(path: &Path) -> io::Result<LocalFolders> {
    let Some(text) = read_text(path)? else {
        return Ok(LocalFolders::new());
    };
    let mut local: LocalFolders = serde_json::from_str(&text)?;
    local.retain(|id, dir| {
        let ok = dir.is_absolute();
        if !ok {
            log::warn!(
                "{}: ignoring {id}, its folder is not absolute",
                path.display()
            );
        }
        ok
    });
    Ok(local)
}

pub fn save_local(path: &Path, local: &LocalFolders) -> io::Result<()> {
    write_json(path, local)
}

/// The text of a file without its byte order mark, or None when there is no
/// such file.
fn read_text(path: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text.trim_start_matches('\u{feff}').to_string())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Missing gives the default; a corrupt file is renamed to
/// `<name>.bak-<unix seconds>` and gives the default. Any other read
/// error, or a corrupt file that cannot be moved aside, is an error.
fn read_json<T: DeserializeOwned + Default>(path: &Path) -> io::Result<T> {
    let Some(text) = read_text(path)? else {
        return Ok(T::default());
    };
    match serde_json::from_str(&text) {
        Ok(v) => Ok(v),
        Err(e) => {
            log::warn!("{} is not valid ({e}); starting without it", path.display());
            let unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let mut name = path.file_name().unwrap_or_default().to_os_string();
            name.push(format!(".bak-{unix}"));
            std::fs::rename(path, path.with_file_name(name))?;
            Ok(T::default())
        }
    }
}

/// Writes `<path>.tmp` next to the target, then renames it over the target.
fn write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn perms(network: &[&str]) -> Permissions {
        Permissions {
            network: network.iter().map(|x| x.to_string()).collect(),
            ..Permissions::default()
        }
    }

    fn with_battery(network: &[&str]) -> Permissions {
        Permissions {
            battery: true,
            load: false,
            ..perms(network)
        }
    }

    fn with_media(network: &[&str]) -> Permissions {
        Permissions {
            media: true,
            ..perms(network)
        }
    }

    fn text(dir: &tempfile::TempDir, name: &str) -> String {
        std::fs::read_to_string(dir.path().join(name)).unwrap()
    }

    fn moved_aside(dir: &tempfile::TempDir, name: &str) -> bool {
        let prefix = format!("{name}.bak-");
        let files = std::fs::read_dir(dir.path()).unwrap().flatten();
        files
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .any(|n| n.starts_with(&prefix))
    }

    #[test]
    fn within_when_subset() {
        let ab = perms(&["a.com", "b.com"]);
        assert!(is_within(&perms(&["a.com"]), &ab));
        assert!(!is_within(&perms(&["c.com"]), &ab));
        assert!(is_within(&perms(&["A.COM"]), &ab));
        assert!(is_within(&Permissions::default(), &Permissions::default()));
    }

    #[test]
    fn battery_counts_in_a_review() {
        let (asks, not, media) = (with_battery(&[]), perms(&[]), with_media(&[]));
        assert!(!is_within(&asks, &not));
        assert!(!is_within(&asks, &media));
        assert!(is_within(&not, &asks));
        assert!(is_within(&asks, &asks));
        assert!(added(&asks, &media).battery);
        assert!(!added(&asks, &asks).battery);
        assert!(!added(&not, &not).battery);
    }

    #[test]
    fn battery_is_kept_next_to_media() {
        let dir = tempfile::tempdir().unwrap();
        let prev = Approvals::load(dir.path());
        let mut a = prev.clone();
        a.set("x", Path::new("x"), with_battery(&["a.com"]));
        a.set("y", Path::new("y"), with_media(&[]));
        a.save(dir.path(), &prev).unwrap();
        // Perchbar 0.5.0 sets this file aside when it knows a field not.
        assert!(!text(&dir, APPROVALS_FILE).contains("battery"));
        let given: serde_json::Value =
            serde_json::from_str(&text(&dir, APPROVED_FOLDERS_FILE)).unwrap();
        let want = serde_json::json!({
            "x": {"folder": "x", "media": false, "battery": true},
            "y": {"folder": "y", "media": true},
        });
        assert_eq!(given, want);
        let back = Approvals::load(dir.path());
        assert_eq!(
            back.get("x", Path::new("x")),
            Some(with_battery(&["a.com"]))
        );
        assert_eq!(back.get("x", Path::new("other")), None);
        // As 0.6.0 writes it back.
        let old = r#"{"x": {"folder": "x", "media": false}}"#;
        std::fs::write(dir.path().join(APPROVED_FOLDERS_FILE), old).unwrap();
        let back = Approvals::load(dir.path());
        assert_eq!(back.get("x", Path::new("x")), Some(perms(&["a.com"])));
    }

    fn with_load(network: &[&str]) -> Permissions {
        Permissions {
            load: true,
            ..perms(network)
        }
    }

    #[test]
    fn load_counts_in_a_review() {
        let (asks, not, battery) = (with_load(&[]), perms(&[]), with_battery(&[]));
        assert!(!is_within(&asks, &not));
        assert!(!is_within(&asks, &battery));
        assert!(is_within(&not, &asks));
        assert!(is_within(&asks, &asks));
        assert!(added(&asks, &battery).load);
        assert!(!added(&asks, &asks).load);
        assert!(!added(&not, &not).load);
    }

    #[test]
    fn load_is_kept_next_to_battery() {
        let dir = tempfile::tempdir().unwrap();
        let prev = Approvals::load(dir.path());
        let mut a = prev.clone();
        a.set("x", Path::new("x"), with_load(&["a.com"]));
        a.set("y", Path::new("y"), with_battery(&[]));
        a.save(dir.path(), &prev).unwrap();
        assert!(!text(&dir, APPROVALS_FILE).contains("load"));
        let given: serde_json::Value =
            serde_json::from_str(&text(&dir, APPROVED_FOLDERS_FILE)).unwrap();
        let want = serde_json::json!({
            "x": {"folder": "x", "media": false, "load": true},
            "y": {"folder": "y", "media": false, "battery": true},
        });
        assert_eq!(given, want);
        let back = Approvals::load(dir.path());
        assert_eq!(back.get("x", Path::new("x")), Some(with_load(&["a.com"])));
        assert_eq!(back.get("y", Path::new("y")), Some(with_battery(&[])));
        assert_eq!(back.get("x", Path::new("other")), None);
    }

    #[test]
    fn media_counts_in_a_review() {
        let (asks, not) = (with_media(&[]), perms(&[]));
        assert!(!is_within(&asks, &not));
        assert!(is_within(&not, &asks));
        assert!(is_within(&asks, &asks));
        assert!(added(&asks, &not).media);
        assert!(!added(&asks, &asks).media);
        assert!(!added(&not, &not).media);
    }

    #[test]
    fn unreadable_files_are_never_overwritten() {
        // A folder where the file goes: reading fails with something other
        // than "not found".
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(APPROVALS_FILE);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("keep"), "x").unwrap();
        let before = Approvals::load(dir.path());
        assert_eq!(before.unreadable(), Some(APPROVALS_FILE));
        let mut a = before.clone();
        a.set("x", Path::new("x"), with_media(&[]));
        assert!(a.save(dir.path(), &before).is_err());
        assert!(path.join("keep").is_file());
        assert!(!dir.path().join(APPROVED_FOLDERS_FILE).exists());
        assert!(load_local(&path).is_err());
        // Missing is fine: nothing to lose.
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(Approvals::load(empty.path()).unreadable(), None);
        assert!(load_local(&empty.path().join("none.json"))
            .unwrap()
            .is_empty());
    }

    /// `approvals.json` as Perchbar 0.5.0 reads it.
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Old {
        network: Vec<String>,
        #[serde(default)]
        files: serde::de::IgnoredAny,
        #[serde(default)]
        sources: serde::de::IgnoredAny,
    }

    #[test]
    fn approvals_json_never_mentions_media() {
        let saved = |p: Permissions| {
            let dir = tempfile::tempdir().unwrap();
            let mut a = Approvals::default();
            a.set("x", Path::new("x"), p.clone());
            a.save(dir.path(), &Approvals::default()).unwrap();
            assert_eq!(
                Approvals::load(dir.path()).get("x", Path::new("x")),
                Some(p)
            );
            dir
        };
        let (plain, media) = (saved(perms(&["a.com"])), saved(with_media(&["a.com"])));
        assert_eq!(text(&media, APPROVALS_FILE), text(&plain, APPROVALS_FILE));
        let old: BTreeMap<String, Old> =
            serde_json::from_str(&text(&media, APPROVALS_FILE)).unwrap();
        assert_eq!(old["x"].network, ["a.com"]);
        let given = |dir| -> serde_json::Value {
            serde_json::from_str(&text(dir, APPROVED_FOLDERS_FILE)).unwrap()
        };
        let expected = |media: bool| serde_json::json!({"x": {"folder": "x", "media": media}});
        assert_eq!(given(&media), expected(true));
        assert_eq!(given(&plain), expected(false));
    }

    #[test]
    fn media_needs_an_entry_in_both_files() {
        // Perchbar 0.5.0 removed the widget and knows only the other file.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(APPROVED_FOLDERS_FILE),
            r#"{"x": {"folder": "x", "media": true}}"#,
        )
        .unwrap();
        let before = Approvals::load(dir.path());
        assert_eq!(before.get("x", Path::new("x")), None);
        // Approved again without media: the old entry does not come back.
        let mut a = before.clone();
        a.set("x", Path::new("x"), perms(&["a.com"]));
        a.save(dir.path(), &before).unwrap();
        assert_eq!(
            Approvals::load(dir.path()).get("x", Path::new("x")),
            Some(perms(&["a.com"]))
        );
    }

    #[test]
    fn an_approval_is_for_one_folder() {
        let data = Path::new(r"C:\Data\Perchbar");
        let mut a = Approvals {
            data_dir: data.to_path_buf(),
            ..Approvals::default()
        };
        let asks = with_media(&["a.com"]);
        a.set("in", &data.join("widgets").join("in"), asks.clone());
        a.set("out", Path::new(r"D:\Mine"), asks.clone());
        let installed = a.get("in", &data.join("Widgets").join("IN"));
        assert_eq!(installed, Some(asks.clone()));
        assert_eq!(a.get("in", &data.join("widgets").join("other")), None);
        assert_eq!(a.get("out", Path::new(r"d:\mine")), Some(asks.clone()));
        assert_eq!(a.get("out", Path::new(r"D:\Mine2")), None);
        // The data folder moves: what is in it moves along.
        a.data_dir = PathBuf::from(r"E:\New");
        assert!(a.get("in", Path::new(r"E:\New\widgets\in")).is_some());
    }

    #[test]
    fn old_approvals_get_the_folder_that_has_them_now() {
        let m: Manifest =
            serde_json::from_value(serde_json::json!({"id": "x", "name": "X", "formatVersion": 1}))
                .unwrap();
        let (own, there) = (PathBuf::from(r"D:\own"), PathBuf::from(r"C:\w\there"));
        let local = LocalFolders::from([("own".to_string(), own.clone())]);
        let installed = Loaded::from([("there".to_string(), (Arc::new(m), there.clone()))]);
        let old = || {
            let dir = tempfile::tempdir().unwrap();
            let json = r#"{"own": {"network": ["a.com"]}, "there": {"network": ["b.com"]}, "gone": {"network": ["c.com"]}}"#;
            std::fs::write(dir.path().join(APPROVALS_FILE), json).unwrap();
            Approvals::load(dir.path())
        };
        let mut a = old();
        a.settle(Some(&local), &installed);
        // The own one also counts while its folder is missing.
        assert_eq!(a.get("own", &own), Some(perms(&["a.com"])));
        assert_eq!(a.get("there", &there), Some(perms(&["b.com"])));
        assert_eq!(a.get("own", &there), None);
        // Another folder that turns up later gets nothing.
        assert_eq!(a.get("gone", &there), None);

        // Without the list nobody knows yet, until it can be read again.
        let mut a = old();
        a.settle(None, &installed);
        assert_eq!(a.get("own", &own), None);
        assert_eq!(a.get("there", &there), None);
        a.settle(Some(&local), &installed);
        assert_eq!(a.get("own", &own), Some(perms(&["a.com"])));
        assert_eq!(a.get("there", &there), None);
    }

    #[test]
    fn removing_clears_both() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = Approvals::default();
        a.set("x", Path::new("x"), with_media(&["a.com"]));
        a.set("y", Path::new("y"), with_media(&[]));
        a.save(dir.path(), &Approvals::default()).unwrap();
        let before = a.clone();
        a.remove("x");
        a.save(dir.path(), &before).unwrap();
        for name in [APPROVALS_FILE, APPROVED_FOLDERS_FILE] {
            let text = text(&dir, name);
            assert!(!text.contains("\"x\""), "{name}: {text}");
            assert!(text.contains("\"y\""), "{name}: {text}");
        }
    }

    #[test]
    fn a_broken_file_with_folders_takes_the_approval_away() {
        let asks: Arc<Manifest> = Arc::new(
            serde_json::from_value(serde_json::json!({
                "id": "x", "name": "X", "formatVersion": 1,
                "permissions": {"network": ["a.com"], "media": true}
            }))
            .unwrap(),
        );
        let approved = || {
            let dir = tempfile::tempdir().unwrap();
            let mut a = Approvals::default();
            a.set("x", Path::new("x"), asks.permissions.clone());
            a.save(dir.path(), &Approvals::default()).unwrap();
            dir
        };
        let waits_for_allow = |a: &Approvals| {
            assert_eq!(a.get("x", Path::new("x")), None);
            let e = entry(
                asks.clone(),
                PathBuf::from("x"),
                a.get("x", Path::new("x")).as_ref(),
            );
            assert_eq!(e.blocked.as_deref(), Some(REVIEW_REASON));
            let added = added(&asks.permissions, &e.approved);
            assert_eq!(added, with_media(&["a.com"]));
        };

        let dir = approved();
        std::fs::write(dir.path().join(APPROVED_FOLDERS_FILE), "{ broken").unwrap();
        let a = Approvals::load(dir.path());
        waits_for_allow(&a);
        assert_eq!(a.unreadable(), None);
        assert!(moved_aside(&dir, APPROVED_FOLDERS_FILE));

        let dir = approved();
        let path = dir.path().join(APPROVED_FOLDERS_FILE);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("keep"), "x").unwrap();
        let before = Approvals::load(dir.path());
        waits_for_allow(&before);
        assert_eq!(before.unreadable(), Some(APPROVED_FOLDERS_FILE));
        let mut a = before.clone();
        a.set("y", Path::new("y"), with_media(&[]));
        assert!(a.save(dir.path(), &before).is_err());
        assert!(path.join("keep").is_file());
        assert!(!text(&dir, APPROVALS_FILE).contains("\"y\""));
    }

    #[test]
    fn a_failed_save_puts_the_first_file_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut before = Approvals::load(dir.path());
        before.set("x", Path::new("x"), perms(&["a.com"]));
        before.save(dir.path(), &Approvals::default()).unwrap();
        // A folder where the temporary file goes.
        std::fs::create_dir(dir.path().join(format!("{APPROVED_FOLDERS_FILE}.tmp"))).unwrap();
        let mut a = before.clone();
        a.set("y", Path::new("y"), with_media(&["b.com"]));
        assert!(a.save(dir.path(), &before).is_err());
        assert_eq!(Approvals::load(dir.path()), before);
    }

    #[test]
    fn empty_permissions_are_never_blocked() {
        let m: Manifest = serde_json::from_value(serde_json::json!(
            {"id": "x", "name": "X", "formatVersion": 1}
        ))
        .unwrap();
        let e = entry(Arc::new(m.clone()), PathBuf::from("x"), None);
        assert_eq!(e.blocked, None);
        let mut asks = m;
        asks.permissions.network = vec!["a.com".into()];
        let e = entry(Arc::new(asks), PathBuf::from("x"), None);
        assert_eq!(e.blocked.as_deref(), Some(REVIEW_REASON));
        assert_eq!(e.approved, Permissions::default());
    }

    #[test]
    fn added_lists_only_what_is_new() {
        let asked = perms(&["a.com", "B.com", "c.com"]);
        let approved = perms(&["A.com", "b.com"]);
        assert_eq!(added(&asked, &approved), perms(&["c.com"]));
    }

    #[test]
    fn approvals_round_trip_and_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("sub");
        let before = Approvals::load(&data);
        assert_eq!(before.get("x", Path::new("x")), None);
        let mut a = before.clone();
        a.set("x", Path::new("x"), perms(&["a.com"]));
        a.save(&data, &before).unwrap();
        assert_eq!(
            Approvals::load(&data).get("x", Path::new("x")),
            Some(perms(&["a.com"]))
        );

        std::fs::write(dir.path().join(APPROVALS_FILE), "{ not json").unwrap();
        assert_eq!(Approvals::load(dir.path()).get("x", Path::new("x")), None);
        // The broken file is kept aside, not overwritten.
        assert!(moved_aside(&dir, APPROVALS_FILE));
    }

    #[test]
    fn approvals_from_0_4_0_keep_their_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(APPROVALS_FILE);
        let json = serde_json::json!({
            "empty": {"network": ["a.com"], "files": [], "sources": []},
            "filled": {"network": ["b.com"], "files": ["x.txt"], "sources": ["cpu"]},
        });
        std::fs::write(&path, json.to_string()).unwrap();
        let a = Approvals::load(dir.path());
        assert_eq!(a.get("empty", Path::new("x")), Some(perms(&["a.com"])));
        assert_eq!(a.get("filled", Path::new("x")), Some(perms(&["b.com"])));
        // Not taken for a corrupt file and moved aside.
        assert!(path.is_file());
        a.save(dir.path(), &Approvals::default()).unwrap();
        assert_eq!(Approvals::load(dir.path()), a);
    }

    #[test]
    fn old_files_and_sources_give_and_block_nothing() {
        let asks = |network: &[&str]| -> Arc<Manifest> {
            let json = serde_json::json!({
                "id": "x", "name": "X", "formatVersion": 1,
                "permissions": {"network": network, "files": ["x.txt"], "sources": ["cpu"]}
            });
            Arc::new(serde_json::from_value(json).unwrap())
        };
        // 0.4.0 waited for a review of the files; now only hosts count.
        let e = entry(
            asks(&["a.com"]),
            PathBuf::from("x"),
            Some(&perms(&["a.com"])),
        );
        assert_eq!(e.blocked, None);
        assert_eq!(e.approved, perms(&["a.com"]));
        // A host that was not approved still waits for review.
        let e = entry(
            asks(&["a.com", "b.com"]),
            PathBuf::from("x"),
            Some(&perms(&["a.com"])),
        );
        assert_eq!(e.blocked.as_deref(), Some(REVIEW_REASON));
        assert_eq!(e.approved, perms(&["a.com"]));
    }

    #[test]
    fn local_folders_drop_relative_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.json");
        let abs = dir.path().join("w");
        let json = serde_json::json!({ "good": abs, "bad": "relative\\w" });
        std::fs::write(&path, json.to_string()).unwrap();
        let local = load_local(&path).unwrap();
        assert_eq!(local.len(), 1);
        assert_eq!(local["good"], abs);
        save_local(&path, &local).unwrap();
        assert_eq!(load_local(&path).unwrap(), local);
    }
}
