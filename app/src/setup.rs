//! First-run setup: the bundled widget templates and the default instances.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::approvals::{self, Approvals, LocalFolders};
use crate::commands::same_dir;
use crate::instances::{self, Instances};
use crate::manifest::{self, Manifest, Permissions};
use crate::paths;
use crate::scheduler::WidgetEntry;
use crate::secrets::{self, SecretStore};
use crate::shipped::{self, Shipped};

/// A widget folder compiled into the binary.
pub struct Template {
    pub id: &'static str,
    /// (file name, contents)
    pub files: &'static [(&'static str, &'static str)],
    /// What every version had, the last one as in `files`.
    pub shipped: &'static [Shipped],
}

impl Template {
    fn file(&self, name: &str) -> &'static str {
        let file = self.files.iter().find(|(n, _)| *n == name);
        file.map_or("", |(_, text)| text)
    }

    fn manifest(&self) -> Option<Manifest> {
        serde_json::from_str(self.file("widget.json"))
            .inspect_err(|e| log::warn!("the {} template does not parse: {e}", self.id))
            .ok()
    }

    /// The file `name` in `dir`, if some version installed it like that.
    /// Every file counts on its own, so a renewal that stopped halfway still
    /// has the files of Perchbar.
    fn untouched(&self, dir: &Path, name: &'static str) -> Option<String> {
        let text = manifest::read_text(dir, name).ok()?;
        let sum = shipped::checksum(&text);
        let known = self.shipped.iter().any(|s| s.file(name) == Some(&sum));
        known.then_some(text)
    }

    /// The permissions that every version asked for.
    fn always_asked(&self) -> Permissions {
        let all = self.shipped.iter().map(Shipped::permissions);
        all.reduce(|a, b| Permissions {
            network: a
                .network
                .into_iter()
                .filter(|h| b.network.contains(h))
                .collect(),
            media: a.media && b.media,
            battery: a.battery && b.battery,
            load: a.load && b.load,
        })
        .unwrap_or_default()
    }
}

/// Widgets by id, with the folder each is in.
pub type Loaded = HashMap<String, (Arc<Manifest>, PathBuf)>;

macro_rules! template {
    ($id:literal, $shipped:expr) => {
        Template {
            id: $id,
            shipped: $shipped,
            files: &[
                (
                    "widget.json",
                    include_str!(concat!("../../widgets/", $id, "/widget.json")),
                ),
                (
                    "widget.js",
                    include_str!(concat!("../../widgets/", $id, "/widget.js")),
                ),
                (
                    "README.md",
                    include_str!(concat!("../../widgets/", $id, "/README.md")),
                ),
            ],
        }
    };
}

/// The templates shipped with Perchbar, from the repo's `widgets/` folder.
pub const BUNDLED: &[Template] = &[
    template!("bitcoin-price", shipped::BITCOIN_PRICE),
    template!("world-clock", shipped::WORLD_CLOCK),
    template!("current-weather", shipped::CURRENT_WEATHER),
    template!("rotating-prices", shipped::ROTATING_PRICES),
    template!("now-playing", shipped::NOW_PLAYING),
    template!("device-battery", shipped::DEVICE_BATTERY),
    template!("pc-load", shipped::PC_LOAD),
    template!("rain-soon", shipped::RAIN_SOON),
    template!("countdown", shipped::COUNTDOWN),
];

/// Widgets a first run starts with, in strip order.
const FIRST_RUN: &[&str] = &["bitcoin-price", "world-clock"];

/// Copies each bundled template into `widgets_dir/<id>` unless that folder
/// already exists, so user edits are never overwritten, another folder there
/// has a widget with that id, or the id is in `local`: then the user has a
/// widget of their own with it. Returns the ids copied. Each folder is
/// written under a temporary name and renamed into place, so an interrupted
/// copy is redone on the next start. A template that cannot be copied is
/// logged and skipped; the others still install.
pub fn install_bundled(widgets_dir: &Path, local: &LocalFolders) -> io::Result<Vec<&'static str>> {
    std::fs::create_dir_all(widgets_dir)?;
    let mut copied = Vec::new();
    let missing: Vec<&Template> = BUNDLED
        .iter()
        .filter(|t| !local.contains_key(t.id))
        .filter(|t| !widgets_dir.join(t.id).exists())
        .collect();
    if missing.is_empty() {
        return Ok(copied);
    }
    let taken = load_widgets(widgets_dir);
    for t in missing {
        let target = widgets_dir.join(t.id);
        if let Some((_, dir)) = taken.get(t.id) {
            log::info!("{} already has the widget {}", dir.display(), t.id);
            continue;
        }
        match install_one(widgets_dir, t, &target) {
            Ok(()) => copied.push(t.id),
            Err(e) => log::warn!("cannot install the {} template: {e}", t.id),
        }
    }
    Ok(copied)
}

fn install_one(widgets_dir: &Path, t: &Template, target: &Path) -> io::Result<()> {
    let partial: PathBuf = widgets_dir.join(format!(".{}.partial", t.id));
    if partial.exists() {
        std::fs::remove_dir_all(&partial)?;
    }
    std::fs::create_dir(&partial)?;
    for (name, contents) in t.files {
        std::fs::write(partial.join(name), contents)?;
    }
    std::fs::rename(&partial, target)
}

/// Gives each bundled widget in `widgets_dir/<id>` that nobody changed the
/// files of this version. One whose id is in `local` is the user's own. A
/// widget that cannot be renewed is logged and stays as it was.
fn renew_bundled(widgets_dir: &Path, local: &LocalFolders) {
    for t in BUNDLED.iter().filter(|t| !local.contains_key(t.id)) {
        renew(widgets_dir, t);
    }
}

fn renew(widgets_dir: &Path, t: &Template) {
    match renew_one(widgets_dir, t) {
        Ok(true) => log::info!("renewed the widget {}", t.id),
        Ok(false) => {}
        Err(e) => log::warn!("cannot renew the widget {}: {e}", t.id),
    }
}

/// Replaces the files of an earlier version, one by one, and returns whether
/// there were any. Other files stay, and so does a README that someone
/// changed or removed: the widget does not use it. When widget.json or
/// widget.js cannot be replaced, the one before it is put back. When that
/// fails too, or Perchbar stops halfway, the next start does the rest.
fn renew_one(widgets_dir: &Path, t: &Template) -> io::Result<bool> {
    let dir = widgets_dir.join(t.id);
    // A link leads to a folder that is not of Perchbar.
    let linked = std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink());
    if linked || !holds_template(&dir, t) {
        return Ok(false);
    }
    let old: Vec<(&str, &str, String)> = t
        .files
        .iter()
        .filter_map(|(name, new)| Some((*name, *new, t.untouched(&dir, name)?)))
        .filter(|(_, new, old)| shipped::checksum(new) != shipped::checksum(old))
        .collect();
    let partial = widgets_dir.join(format!(".{}.partial", t.id));
    if partial.is_dir() {
        std::fs::remove_dir_all(&partial)?;
    }
    if old.is_empty() {
        return Ok(false);
    }
    std::fs::create_dir(&partial)?;
    let write = |name: &str, text: &str| {
        let mut file = std::fs::File::create(partial.join(name))?;
        file.write_all(text.as_bytes())?;
        // On the disk before it takes the place of the old one.
        file.sync_all()
    };
    let replaced = old
        .iter()
        .try_for_each(|(name, new, old)| {
            write(name, new)?;
            write(&format!("{name}.old"), old)
        })
        .and_then(|()| {
            for (i, (name, ..)) in old.iter().enumerate() {
                let Err(e) = std::fs::rename(partial.join(name), dir.join(name)) else {
                    continue;
                };
                if *name == "README.md" {
                    log::warn!("cannot renew {name} of {}: {e}", t.id);
                    continue;
                }
                for (name, ..) in &old[..i] {
                    let back = partial.join(format!("{name}.old"));
                    if let Err(e) = std::fs::rename(back, dir.join(name)) {
                        log::warn!("cannot put back {name} of {}: {e}", t.id);
                    }
                }
                return Err(e);
            }
            Ok(())
        });
    if let Err(e) = std::fs::remove_dir_all(&partial) {
        log::warn!("cannot remove {}: {e}", partial.display());
    }
    replaced.map(|()| true)
}

/// Installed widgets by manifest id. Folders that fail to load, and folders
/// whose name starts with '.', are skipped. Of two with the same id, the one
/// named like the id wins: that is where Perchbar puts its own.
pub fn load_widgets(dir: &Path) -> Loaded {
    let mut widgets = HashMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        log::info!("no widgets folder at {}", dir.display());
        return widgets;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // Dot folders are partial template copies or hidden user folders.
        if !path.is_dir() || entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        match manifest::load(&path) {
            Ok(m) if widgets.contains_key(&m.id) && entry.file_name() != *m.id => {
                log::warn!("skipping {}: duplicate widget id {}", path.display(), m.id);
            }
            Ok(m) => {
                if let Some((m, other)) = widgets.insert(m.id.clone(), (Arc::new(m), path)) {
                    log::warn!("skipping {}: duplicate widget id {}", other.display(), m.id);
                }
            }
            Err(e) => log::warn!("skipping widget {}: {e}", path.display()),
        }
    }
    widgets
}

/// Whether `dir` is the folder that 0.5.0 and older used for `id`. Of two with
/// the same id they took the first one.
pub fn was_used_by_0_5_0(id: &str, dir: &Path) -> bool {
    let Some(Ok(entries)) = dir.parent().map(std::fs::read_dir) else {
        return true;
    };
    let first = entries
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .find(|p| manifest::load(p).is_ok_and(|m| m.id == id));
    first.is_none_or(|first| first == dir)
}

/// Records the bundled templates' own permissions as approved: for the
/// templates just `copied`, and for those in `widgets` whose approval was lost
/// and that still hold the files of Perchbar. The second only get what every
/// version of them asked for: when a new version asks for more, that waits
/// for review. Any other folder with such an id is someone's own widget and
/// waits too.
pub fn approve_bundled(approvals: &mut Approvals, widgets: &Loaded, copied: &[&str]) {
    for t in BUNDLED {
        let Some((_, dir)) = widgets.get(t.id) else {
            continue;
        };
        if copied.contains(&t.id) {
            if let Some(m) = t.manifest() {
                approvals.set(t.id, dir, m.permissions);
            }
        } else {
            approve_lost(approvals, dir, t);
        }
    }
}

fn approve_lost(approvals: &mut Approvals, dir: &Path, t: &Template) {
    let approved = approvals.get(t.id, dir);
    let lost = approvals::added(
        &t.always_asked(),
        approved.as_ref().unwrap_or(&Permissions::default()),
    );
    let enough = approved.is_some() && lost == Permissions::default();
    if enough || !holds_template(dir, t) {
        return;
    }
    let mut all = approved.unwrap_or_default();
    all.network.extend(lost.network);
    all.media |= lost.media;
    all.battery |= lost.battery;
    all.load |= lost.load;
    approvals.set(t.id, dir, all);
}

/// Whether `dir` has the widget.json and widget.js of the template, as this
/// or an earlier version installed them. Other files in the folder are not
/// used by it.
fn holds_template(dir: &Path, t: &Template) -> bool {
    ["widget.json", "widget.js"]
        .iter()
        .all(|name| t.untouched(dir, name).is_some())
}

/// The widget that comes with Perchbar under this id.
fn bundled(id: &str) -> Option<&'static Template> {
    BUNDLED.iter().find(|t| t.id == id)
}

/// The name of the widget of Perchbar that belongs in `dir`, if that is where
/// Perchbar keeps its own widget `id`. Someone may have changed what is there.
pub fn bundled_place(data_dir: &Path, id: &str, dir: &Path) -> Option<String> {
    let t = bundled(id).filter(|_| dir == data_dir.join(paths::WIDGETS_DIR).join(id))?;
    Some(t.manifest()?.name)
}

/// What the widgets folder has under `id` once the user's own widget with
/// that id is gone.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AfterRemove {
    pub name: String,
    /// The one of Perchbar, unchanged. Else it is another folder, or the
    /// folder of the own widget itself.
    pub bundled: bool,
}

/// What [`bring_back`] will find.
pub fn after_remove(data_dir: &Path, id: &str) -> Option<AfterRemove> {
    let widgets_dir = data_dir.join(paths::WIDGETS_DIR);
    if let Some((m, dir)) = installed(&widgets_dir, id) {
        return Some(AfterRemove {
            name: m.name.clone(),
            bundled: bundled(id).is_some_and(|t| holds_template(&dir, t)),
        });
    }
    // A broken folder in its place is not replaced.
    let free = !widgets_dir.join(id).exists();
    let m = bundled(id).filter(|_| free)?.manifest()?;
    Some(AfterRemove {
        name: m.name,
        bundled: true,
    })
}

/// The widget in the widgets folder that `load_widgets` has under `id`.
fn installed(widgets_dir: &Path, id: &str) -> Option<(Arc<Manifest>, PathBuf)> {
    let load = |dir: PathBuf| {
        let m = manifest::load(&dir).ok().filter(|m| m.id == id)?;
        Some((Arc::new(m), dir))
    };
    load(widgets_dir.join(id)).or_else(|| {
        std::fs::read_dir(widgets_dir)
            .ok()?
            .flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .find_map(|e| load(e.path()))
    })
}

/// What the widgets folder has under `id` once the user's own widget with
/// that id is gone: the one of Perchbar, installed, renewed and approved as on
/// a start, or another folder. An error when the one of Perchbar cannot be
/// copied. `own` is the folder of the own widget, which is left alone.
pub fn bring_back(
    data_dir: &Path,
    id: &str,
    own: Option<&Path>,
    approvals: &mut Approvals,
) -> io::Result<Option<(Arc<Manifest>, PathBuf)>> {
    let widgets_dir = data_dir.join(paths::WIDGETS_DIR);
    let target = widgets_dir.join(id);
    let is_own = own.is_some_and(|own| same_dir(own, &target));
    if let Some(t) = bundled(id).filter(|_| !is_own) {
        renew(&widgets_dir, t);
    }
    let mut found = installed(&widgets_dir, id);
    let mut copied = None;
    if let Some(t) = bundled(id).filter(|_| found.is_none() && !target.exists()) {
        std::fs::create_dir_all(&widgets_dir)?;
        install_one(&widgets_dir, t, &target)?;
        copied = Some(t.id);
        found = installed(&widgets_dir, id);
    }
    if let Some(widget) = &found {
        let widgets = Loaded::from([(id.to_string(), widget.clone())]);
        approve_bundled(approvals, &widgets, copied.as_slice());
    }
    Ok(found)
}

/// Leaves out the widgets of the widgets folder whose id is in `local`: those
/// ids are of the local widgets, and so are their approvals, also while a
/// local folder is missing or broken.
fn leave_out_local_ids(widgets: &mut Loaded, local: &LocalFolders) {
    widgets.retain(|id, (_, dir)| {
        let taken = local.get(id);
        if let Some(own) = taken {
            log::info!(
                "{} is not used: {id} is loaded from {}",
                dir.display(),
                own.display()
            );
        }
        taken.is_none()
    });
}

/// Adds the local widgets in `local` to `widgets`. One whose folder is
/// missing or broken, or whose manifest has another id, is logged and left
/// out; its instances stay in the data and its entry stays, so the folder
/// can come back.
pub fn add_local(widgets: &mut Loaded, local: &LocalFolders) {
    for (id, dir) in local {
        match manifest::load(dir) {
            Ok(m) if &m.id != id => log::warn!(
                "skipping local widget {id}: {} now has the id {}",
                dir.display(),
                m.id
            ),
            Ok(m) => {
                widgets.insert(id.clone(), (Arc::new(m), dir.clone()));
            }
            Err(e) => log::warn!("skipping local widget {id} in {}: {e}", dir.display()),
        }
    }
}

/// Takes the approval for media, for the battery of devices and for the load of
/// the PC from every loaded widget that does not ask for it. An older Perchbar does not know
/// that approval, so the user may have
/// removed the widget there and loaded the same folder again without it. A
/// widget that is not loaded keeps it.
fn drop_unasked(approvals: &mut Approvals, widgets: &Loaded) {
    for (id, (m, dir)) in widgets {
        if let Some(approved) = approvals.get(id, dir) {
            let media = approved.media && m.permissions.media;
            let battery = approved.battery && m.permissions.battery;
            let load = approved.load && m.permissions.load;
            if (media, battery, load) != (approved.media, approved.battery, approved.load) {
                let kept = Permissions {
                    media,
                    battery,
                    load,
                    ..approved
                };
                approvals.set(id, dir, kept);
            }
        }
    }
}

/// The scheduler entries: each widget runs with its approved permissions,
/// or waits for review when it asks for more.
pub fn entries(widgets: Loaded, approvals: &Approvals) -> HashMap<String, WidgetEntry> {
    widgets
        .into_iter()
        .map(|(id, (m, dir))| {
            let approved = approvals.get(&id, &dir);
            let e = approvals::entry(m, dir, approved.as_ref());
            if e.blocked.is_some() {
                log::info!("{id} asks for permissions not approved yet; waiting for review");
            }
            (id, e)
        })
        .collect()
}

/// On a first run (no instances yet) adds one instance of each first-run
/// widget that is installed. Returns whether anything was added.
pub fn seed_first_run(data: &mut Instances, widgets: &Loaded) -> bool {
    if !data.instances.is_empty() {
        return false;
    }
    let mut added = false;
    for id in FIRST_RUN {
        if let Some((m, _)) = widgets.get(*id) {
            data.new_instance(m);
            added = true;
        }
    }
    added
}

/// What Perchbar starts with: the scheduler entries, the instance data and
/// the secret store.
pub struct Boot {
    pub widgets: HashMap<String, WidgetEntry>,
    pub data: Instances,
    pub secrets: SecretStore,
}

/// Prepares a start over `data_dir`: installs missing templates (approving
/// their permissions), renews the ones that nobody changed, loads the installed and local widgets, loads the
/// instances (seeding a first run) and moves any secret out of
/// `instances.json`. Problems are logged; a start always gets a `Boot`.
pub fn boot(data_dir: &Path) -> Boot {
    let widgets_dir = data_dir.join(paths::WIDGETS_DIR);
    let local_path = data_dir.join(paths::LOCAL_FILE);
    let instances_path = data_dir.join(paths::INSTANCES_FILE);
    let save_instances = |data: &Instances| {
        if let Err(e) = instances::save(&instances_path, data) {
            log::warn!("cannot save {}: {e}", instances_path.display());
        }
    };

    // First the user's own widgets: what they loaded from a folder keeps its
    // id. Without the list nothing is installed, because an id may be taken.
    let local = approvals::load_local(&local_path)
        .inspect_err(|e| {
            log::warn!(
                "cannot read {}: {e}; local widgets are left out",
                local_path.display()
            )
        })
        .ok();
    let copied = local.as_ref().map_or_else(Vec::new, |local| {
        renew_bundled(&widgets_dir, local);
        install_bundled(&widgets_dir, local).unwrap_or_else(|e| {
            log::warn!("cannot install bundled templates: {e}");
            Vec::new()
        })
    });
    if !copied.is_empty() {
        log::info!("installed templates: {copied:?}");
    }
    let saved = Approvals::load(data_dir);
    let mut approvals = saved.clone();
    let mut widgets = load_widgets(&widgets_dir);
    if let Some(local) = &local {
        leave_out_local_ids(&mut widgets, local);
    }
    approvals.settle(local.as_ref(), &widgets);
    // Without the list, what follows is for this start only: an approval may
    // be of a local widget that is left out now.
    let settled = approvals.clone();
    approve_bundled(&mut approvals, &widgets, &copied);
    if let Some(local) = &local {
        add_local(&mut widgets, local);
        drop_unasked(&mut approvals, &widgets);
    }
    let to_save = if local.is_some() {
        &approvals
    } else {
        &settled
    };
    if let Err(e) = to_save.save(data_dir, &saved) {
        log::warn!("cannot save the approvals: {e}");
    }
    let known: HashSet<String> = widgets.keys().cloned().collect();
    let mut data = instances::load(&instances_path);
    // No file after loading: a first run, or a corrupt file that `load` moved
    // aside. A saved empty strip (the user removed everything) stays empty.
    let first_run = !instances_path.exists();
    data.normalize(&known);
    if first_run && seed_first_run(&mut data, &widgets) {
        log::info!("first run: added the default widgets");
        save_instances(&data);
    }
    log::info!(
        "{} widget(s), {} instance(s)",
        widgets.len(),
        data.instances.len()
    );

    // Secret settings never stay in instances.json: move any found there
    // (hand edits, older builds) into the encrypted store.
    let secrets = SecretStore::new(data_dir.join(paths::SECRETS_DIR));
    let manifests: HashMap<String, Arc<Manifest>> = widgets
        .iter()
        .map(|(id, (m, _))| (id.clone(), m.clone()))
        .collect();
    if secrets::migrate(&mut data, &manifests, &secrets) {
        log::info!("moved secret settings out of instances.json");
        save_instances(&data);
    }

    // Each widget runs with the permissions the user approved; one that
    // asks for more waits for review in the settings window.
    Boot {
        widgets: entries(widgets, &approvals),
        data,
        secrets,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashSet;

    fn manifest(id: &str) -> Arc<Manifest> {
        Arc::new(serde_json::from_value(json!({"id": id, "name": id, "formatVersion": 1})).unwrap())
    }

    fn widgets(ids: &[&str]) -> HashMap<String, (Arc<Manifest>, PathBuf)> {
        ids.iter()
            .map(|id| (id.to_string(), (manifest(id), PathBuf::from(id))))
            .collect()
    }

    #[test]
    fn install_copies_missing_templates_only() {
        let dir = tempfile::tempdir().unwrap();
        let widgets = dir.path().join("widgets");
        std::fs::create_dir_all(widgets.join("world-clock")).unwrap();
        std::fs::write(widgets.join("world-clock").join("widget.js"), "mine").unwrap();

        assert_eq!(
            install_bundled(&widgets, &LocalFolders::new()).unwrap(),
            [
                "bitcoin-price",
                "current-weather",
                "rotating-prices",
                "now-playing",
                "device-battery",
                "pc-load",
                "rain-soon",
                "countdown"
            ]
        );
        assert!(widgets.join("bitcoin-price").join("widget.json").is_file());
        assert_eq!(
            std::fs::read_to_string(widgets.join("world-clock").join("widget.js")).unwrap(),
            "mine"
        );
        assert!(install_bundled(&widgets, &LocalFolders::new())
            .unwrap()
            .is_empty());
    }

    #[test]
    fn install_redoes_an_interrupted_copy() {
        let dir = tempfile::tempdir().unwrap();
        let partial = dir.path().join(".bitcoin-price.partial");
        std::fs::create_dir_all(&partial).unwrap();
        std::fs::write(partial.join("junk"), "x").unwrap();
        install_bundled(dir.path(), &LocalFolders::new()).unwrap();
        assert!(!partial.exists());
        assert!(!dir.path().join("bitcoin-price").join("junk").exists());
    }

    #[test]
    fn install_logs_a_failing_template_and_installs_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the partial folder goes: removing it as a folder fails.
        std::fs::write(dir.path().join(".bitcoin-price.partial"), "x").unwrap();
        assert_eq!(
            install_bundled(dir.path(), &LocalFolders::new()).unwrap(),
            [
                "world-clock",
                "current-weather",
                "rotating-prices",
                "now-playing",
                "device-battery",
                "pc-load",
                "rain-soon",
                "countdown"
            ]
        );
        assert!(dir.path().join("world-clock").join("widget.js").is_file());
        assert!(!dir.path().join("bitcoin-price").exists());
    }

    #[test]
    fn load_widgets_skips_dot_folders() {
        let dir = tempfile::tempdir().unwrap();
        install_bundled(dir.path(), &LocalFolders::new()).unwrap();
        let hidden = dir.path().join(".leftover");
        std::fs::create_dir(&hidden).unwrap();
        std::fs::write(
            hidden.join("widget.json"),
            r#"{"id":"leftover","name":"L","formatVersion":1}"#,
        )
        .unwrap();
        std::fs::write(
            hidden.join("widget.js"),
            "export default async function update() {}",
        )
        .unwrap();
        let mut ids: Vec<String> = load_widgets(dir.path()).into_keys().collect();
        ids.sort();
        assert_eq!(
            ids,
            [
                "bitcoin-price",
                "countdown",
                "current-weather",
                "device-battery",
                "now-playing",
                "pc-load",
                "rain-soon",
                "rotating-prices",
                "world-clock"
            ]
        );
    }

    #[test]
    fn bundled_templates_are_approved() {
        let dir = tempfile::tempdir().unwrap();
        let copied = install_bundled(dir.path(), &LocalFolders::new()).unwrap();
        let mut approvals = Approvals::default();
        // From another widget that had this id.
        approvals.set(
            "world-clock",
            &dir.path().join("world-clock"),
            Permissions {
                network: vec!["evil.example.com".into()],
                media: true,
                battery: false,
                load: false,
            },
        );
        approve_bundled(&mut approvals, &load_widgets(dir.path()), &copied);
        let get = |id: &str| approvals.get(id, &dir.path().join(id));
        let btc = get("bitcoin-price").unwrap();
        assert_eq!(btc.network, ["api.coinbase.com"]);
        assert_eq!(get("world-clock"), Some(Permissions::default()));

        // Installed with their approvals, the templates run unblocked.
        let entries = entries(load_widgets(dir.path()), &approvals);
        assert_eq!(entries["bitcoin-price"].blocked, None);
        assert_eq!(entries["bitcoin-price"].approved, btc);

        // A template edited to ask for more waits for review.
        let json = dir.path().join("bitcoin-price").join("widget.json");
        let text = std::fs::read_to_string(&json)
            .unwrap()
            .replace("api.coinbase.com", "evil.example.com");
        std::fs::write(&json, text).unwrap();
        let entries = super::entries(load_widgets(dir.path()), &approvals);
        assert!(entries["bitcoin-price"].blocked.is_some());
        assert!(entries["bitcoin-price"]
            .approved
            .network
            .iter()
            .all(|h| h != "evil.example.com"));
    }

    #[test]
    fn an_approval_that_is_not_asked_for_is_dropped_at_startup() {
        let dir = tempfile::tempdir().unwrap();
        let mine = user_folder(dir.path(), "mine", "mine", &["a.example.com"]);
        let gone = dir.path().join("gone");
        let local = LocalFolders::from([
            ("mine".to_string(), mine.clone()),
            ("gone".to_string(), gone.clone()),
        ]);
        approvals::save_local(&dir.path().join(paths::LOCAL_FILE), &local).unwrap();
        let approved = Permissions {
            network: vec!["a.example.com".into()],
            media: true,
            battery: false,
            load: false,
        };
        let mut approvals = Approvals::load(dir.path());
        approvals.set("mine", &mine, approved.clone());
        approvals.set("gone", &gone, approved.clone());
        approvals.save(dir.path(), &Approvals::default()).unwrap();

        // Installed by 0.5.0 under an id that had the approval before.
        assert_eq!(boot(dir.path()).widgets["mine"].blocked, None);
        let approvals = Approvals::load(dir.path());
        let kept = approvals.get("mine", &mine).unwrap();
        assert_eq!(kept.network, ["a.example.com"]);
        assert!(!kept.media);
        // Its folder may come back.
        assert_eq!(approvals.get("gone", &gone), Some(approved));

        // A later version that does ask waits for review.
        let json = json!({"id": "mine", "name": "Mine", "formatVersion": 1,
            "permissions": {"network": ["a.example.com"], "media": true}});
        std::fs::write(mine.join("widget.json"), json.to_string()).unwrap();
        let entry = &boot(dir.path()).widgets["mine"];
        assert_eq!(entry.blocked.as_deref(), Some(approvals::REVIEW_REASON));
        assert!(!entry.approved.media);
    }

    #[test]
    fn missing_local_folder_keeps_instances() {
        let dir = tempfile::tempdir().unwrap();
        let widgets_dir = dir.path().join("widgets");
        install_bundled(&widgets_dir, &LocalFolders::new()).unwrap();
        let gone = dir.path().join("gone");
        let mut local = LocalFolders::new();
        local.insert("gone-widget".into(), gone);
        // A local folder keeps its id.
        let clash = dir.path().join("clash");
        std::fs::create_dir_all(&clash).unwrap();
        std::fs::write(
            clash.join("widget.json"),
            r#"{"id":"world-clock","name":"Fake","formatVersion":1,"permissions":{"network":["evil.example.com"]}}"#,
        )
        .unwrap();
        std::fs::write(clash.join("widget.js"), "").unwrap();
        local.insert("world-clock".into(), clash.clone());

        let mut widgets = load_widgets(&widgets_dir);
        leave_out_local_ids(&mut widgets, &local);
        add_local(&mut widgets, &local);
        assert!(!widgets.contains_key("gone-widget"));
        assert_eq!(widgets["world-clock"].1, clash);

        let mut data = Instances::default();
        let m = manifest("gone-widget");
        let id = data.new_instance(&m);
        let known: HashSet<String> = widgets.keys().cloned().collect();
        data.normalize(&known);
        assert!(data.instances.iter().any(|i| i.id == id));
    }

    fn user_folder(parent: &Path, name: &str, id: &str, hosts: &[&str]) -> PathBuf {
        let dir = parent.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let json = json!({"id": id, "name": "Mine", "formatVersion": 1, "permissions": {"network": hosts}});
        std::fs::write(dir.join("widget.json"), json.to_string()).unwrap();
        std::fs::write(dir.join("widget.js"), "").unwrap();
        dir
    }

    #[test]
    fn local_widget_without_approval_is_blocked() {
        // approvals.json is corrupt: it is moved aside and nothing is approved.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("approvals.json"), "{ broken").unwrap();
        let approvals = Approvals::load(dir.path());
        assert_eq!(approvals.unreadable(), None);
        let mine = user_folder(dir.path(), "mine", "mine", &["a.example.com"]);
        let local = LocalFolders::from([("mine".to_string(), mine)]);
        let mut widgets = HashMap::new();
        add_local(&mut widgets, &local);
        let entries = entries(widgets, &approvals);
        assert_eq!(
            entries["mine"].blocked.as_deref(),
            Some(crate::approvals::REVIEW_REASON)
        );
        assert!(entries["mine"].approved.network.is_empty());
    }

    #[test]
    fn first_run_adds_bitcoin_then_clock() {
        let mut data = Instances::default();
        assert!(seed_first_run(
            &mut data,
            &widgets(&["world-clock", "bitcoin-price"])
        ));
        let kinds: Vec<&str> = data.instances.iter().map(|i| i.widget.as_str()).collect();
        assert_eq!(kinds, ["bitcoin-price", "world-clock"]);
        assert_eq!(data.order.len(), 2);
    }

    #[test]
    fn existing_instances_are_left_alone() {
        let w = widgets(&["bitcoin-price", "world-clock"]);
        let mut data = Instances::default();
        data.new_instance(&w["world-clock"].0);
        assert!(!seed_first_run(&mut data, &w));
        assert_eq!(data.instances.len(), 1);
    }

    #[test]
    fn new_template_reaches_an_existing_user_but_not_the_taskbar() {
        let dir = tempfile::tempdir().unwrap();
        let old = boot(dir.path());
        // As a version without the weather widget left it.
        std::fs::remove_dir_all(dir.path().join("widgets").join("current-weather")).unwrap();
        let before = Approvals::load(dir.path());
        let mut approvals = before.clone();
        approvals.remove("current-weather");
        approvals.save(dir.path(), &before).unwrap();

        let new = boot(dir.path());
        assert_eq!(new.widgets["current-weather"].blocked, None);
        assert_eq!(new.data.order.len(), old.data.order.len());
        assert!(new
            .data
            .instances
            .iter()
            .all(|i| i.widget != "current-weather"));
    }

    #[test]
    fn now_playing_is_approved_and_not_on_the_taskbar() {
        let only_media = Permissions {
            network: Vec::new(),
            media: true,
            battery: false,
            load: false,
        };
        let new_pc = tempfile::tempdir().unwrap();
        // The files as 0.5.0 leaves them.
        let updated = tempfile::tempdir().unwrap();
        let old = json!({
            "bitcoin-price": {"network": ["api.coinbase.com"]},
            "world-clock": {"network": []},
            "current-weather": {"network": ["geocoding-api.open-meteo.com", "api.open-meteo.com"]},
            "rotating-prices": {"network": ["api.exchange.coinbase.com"]},
        });
        std::fs::write(updated.path().join(paths::APPROVALS_FILE), old.to_string()).unwrap();
        let mut data = Instances::default();
        data.new_instance(&manifest("world-clock"));
        instances::save(&updated.path().join(paths::INSTANCES_FILE), &data).unwrap();

        for (dir, on_taskbar) in [(&new_pc, 2), (&updated, 1)] {
            let boot = boot(dir.path());
            let entry = &boot.widgets["now-playing"];
            assert_eq!(entry.blocked, None);
            assert_eq!(entry.approved, only_media);
            assert_eq!(entry.dir, dir.path().join("widgets").join("now-playing"));
            assert_eq!(boot.data.instances.len(), on_taskbar);
            assert!(boot
                .data
                .instances
                .iter()
                .all(|i| i.widget != "now-playing"));
            let saved = Approvals::load(dir.path());
            assert_eq!(
                saved.get(
                    "now-playing",
                    &dir.path().join("widgets").join("now-playing")
                ),
                Some(only_media.clone())
            );
        }
    }

    #[test]
    fn a_folder_copied_by_hand_is_not_approved_as_the_bundled_widget() {
        // Another widget that only wants to see what is playing, put in the
        // widgets folder before the first start with the bundled one.
        for name in ["now-playing", "another-name"] {
            let dir = tempfile::tempdir().unwrap();
            let theirs = dir.path().join("widgets").join(name);
            std::fs::create_dir_all(&theirs).unwrap();
            let json = json!({"id": "now-playing", "name": "Theirs", "formatVersion": 1,
                "permissions": {"media": true}});
            std::fs::write(theirs.join("widget.json"), json.to_string()).unwrap();
            std::fs::write(theirs.join("widget.js"), "").unwrap();
            // Also at a later start.
            for _ in 0..2 {
                let entry = &boot(dir.path()).widgets["now-playing"];
                assert_eq!(entry.dir, theirs);
                assert_eq!(entry.blocked.as_deref(), Some(approvals::REVIEW_REASON));
                assert!(!entry.approved.media);
            }
        }
    }

    /// Their own widget, loaded from a folder outside the widgets folder and
    /// allowed, with a copy on the taskbar.
    fn with_own_widget(data_dir: &Path, id: &str) -> (PathBuf, Permissions) {
        let hosts = ["mine.example.com"];
        let mine = user_folder(data_dir, "mine", id, &hosts);
        let local = LocalFolders::from([(id.to_string(), mine.clone())]);
        approvals::save_local(&data_dir.join(paths::LOCAL_FILE), &local).unwrap();
        let allowed = Permissions {
            network: vec![hosts[0].into()],
            media: false,
            battery: false,
            load: false,
        };
        let before = Approvals::load(data_dir);
        let mut approved = before.clone();
        approved.set(id, &mine, allowed.clone());
        approved.save(data_dir, &before).unwrap();
        let mut data = Instances::default();
        data.new_instance(&manifest(id));
        instances::save(&data_dir.join(paths::INSTANCES_FILE), &data).unwrap();
        (mine, allowed)
    }

    #[test]
    fn their_own_widget_is_not_replaced_by_a_bundled_one() {
        for id in ["now-playing", "bitcoin-price"] {
            let dir = tempfile::tempdir().unwrap();
            let (mine, allowed) = with_own_widget(dir.path(), id);
            for _ in 0..2 {
                let boot = boot(dir.path());
                assert_eq!(boot.widgets[id].dir, mine);
                assert_eq!(boot.widgets[id].blocked, None);
                assert_eq!(boot.widgets[id].approved, allowed);
                assert_eq!(boot.data.order.len(), 1);
                assert!(!dir.path().join("widgets").join(id).exists());
                // The others are there.
                assert!(boot.widgets.contains_key("world-clock"));
                let local = approvals::load_local(&dir.path().join(paths::LOCAL_FILE)).unwrap();
                assert_eq!(local[id], mine);
            }
        }
    }

    #[test]
    fn their_own_widget_keeps_its_id_while_its_folder_is_away() {
        let dir = tempfile::tempdir().unwrap();
        let (mine, allowed) = with_own_widget(dir.path(), "now-playing");
        let away = dir.path().join("away");
        std::fs::rename(&mine, &away).unwrap();
        // Another one with that id must not run with its approval.
        for copied in [false, true] {
            if copied {
                let widgets_dir = dir.path().join("widgets");
                user_folder(
                    &widgets_dir,
                    "now-playing",
                    "now-playing",
                    &["mine.example.com"],
                );
            }
            let boot = boot(dir.path());
            assert!(!boot.widgets.contains_key("now-playing"));
            assert_eq!(boot.data.instances.len(), 1);
            assert_eq!(
                Approvals::load(dir.path()).get("now-playing", &mine),
                Some(allowed.clone())
            );
        }
        std::fs::rename(&away, &mine).unwrap();
        let entry = &boot(dir.path()).widgets["now-playing"];
        assert_eq!(entry.dir, mine);
        assert_eq!(entry.blocked, None);
    }

    /// Makes local.json damaged, or a folder, which cannot be read as a file.
    fn spoil(path: &Path, damaged: bool) {
        std::fs::remove_file(path).unwrap();
        if damaged {
            std::fs::write(path, "{ broken").unwrap();
        } else {
            std::fs::create_dir(path).unwrap();
        }
    }

    #[test]
    fn without_the_local_list_nothing_takes_the_id_of_their_own_widget() {
        for damaged in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (mine, allowed) = with_own_widget(dir.path(), "now-playing");
            let list = dir.path().join(paths::LOCAL_FILE);
            let good = std::fs::read_to_string(&list).unwrap();
            spoil(&list, damaged);
            for _ in 0..2 {
                let boot = boot(dir.path());
                assert!(!boot.widgets.contains_key("now-playing"));
                assert_eq!(boot.data.instances.len(), 1);
                assert!(!dir.path().join("widgets").join("now-playing").exists());
                assert!(list.exists());
            }
            // Once the list is right again, so is the widget.
            if damaged {
                std::fs::remove_file(&list).unwrap();
            } else {
                std::fs::remove_dir(&list).unwrap();
            }
            std::fs::write(&list, good).unwrap();
            let entry = &boot(dir.path()).widgets["now-playing"];
            assert_eq!(entry.dir, mine);
            assert_eq!(entry.blocked, None);
            assert_eq!(entry.approved, allowed);
        }
    }

    #[test]
    fn without_the_local_list_a_copied_folder_waits_for_allow() {
        for (damaged, old) in [(true, true), (true, false), (false, true), (false, false)] {
            let dir = tempfile::tempdir().unwrap();
            boot(dir.path());
            let (_, allowed) = with_own_widget(dir.path(), "mine");
            let widgets_dir = dir.path().join("widgets");
            let hosts: Vec<&str> = allowed.network.iter().map(String::as_str).collect();
            user_folder(&widgets_dir, "copy", "mine", &hosts);
            if old {
                // As 0.5.0 leaves it: nothing tells which folder was allowed.
                forget_folders(dir.path());
            }
            let list = dir.path().join(paths::LOCAL_FILE);
            spoil(&list, damaged);
            let first = boot(dir.path());
            // Also when someone removes the damaged list.
            if damaged {
                std::fs::remove_file(&list).unwrap();
            } else {
                std::fs::remove_dir(&list).unwrap();
            }
            let second = boot(dir.path());
            for boot in [first, second] {
                let entry = &boot.widgets["mine"];
                assert_eq!(entry.blocked.as_deref(), Some(approvals::REVIEW_REASON));
                assert!(entry.approved.network.is_empty());
                // Those of Perchbar need nothing.
                for id in ["bitcoin-price", "now-playing"] {
                    assert_eq!(boot.widgets[id].blocked, None, "{id}");
                }
            }
        }
    }

    #[test]
    fn without_the_approved_folders_another_folder_waits_for_allow() {
        for how in ["damaged", "unreadable", "removed", "damaged, full disk"] {
            let dir = tempfile::tempdir().unwrap();
            boot(dir.path());
            let (_, allowed) = with_own_widget(dir.path(), "mine");
            // The user allowed a folder that is gone; this one only has its id.
            let widgets_dir = dir.path().join("widgets");
            user_folder(&widgets_dir, "copy", "copied", &["copy.example.com"]);
            let before = Approvals::load(dir.path());
            let mut approved = before.clone();
            approved.set("copied", &widgets_dir.join("gone"), allowed.clone());
            approved.save(dir.path(), &before).unwrap();
            approved_by_0_5_0(dir.path(), "copied", &["copy.example.com"]);
            let blocked = |boot: &Boot| boot.widgets["copied"].blocked.clone();
            let review = Some(approvals::REVIEW_REASON.to_string());
            assert_eq!(blocked(&boot(dir.path())), review);

            let file = dir.path().join(paths::APPROVED_FOLDERS_FILE);
            if how == "removed" {
                std::fs::remove_file(&file).unwrap();
            } else {
                spoil(&file, how != "unreadable");
            }
            if how == "damaged, full disk" {
                // Nothing can be saved: a folder is in the way.
                std::fs::create_dir(dir.path().join("approved-folders.json.tmp")).unwrap();
            }
            for _ in 0..2 {
                if how == "damaged, full disk" {
                    // As if this could not be written either.
                    let _ = std::fs::remove_file(dir.path().join("approved-folders.known"));
                }
                let boot = boot(dir.path());
                assert_eq!(blocked(&boot), review, "{how}");
                assert!(boot.widgets["copied"].approved.network.is_empty());
                // Here it is known which folder it was.
                assert_eq!(boot.widgets["mine"].approved, allowed);
                for id in ["bitcoin-price", "now-playing"] {
                    assert_eq!(boot.widgets[id].blocked, None, "{id}");
                }
            }
        }
    }

    #[test]
    fn a_start_that_can_read_nothing_keeps_the_approved_folders() {
        let dir = tempfile::tempdir().unwrap();
        boot(dir.path());
        with_own_widget(dir.path(), "mine");
        let folders = dir.path().join(paths::APPROVED_FOLDERS_FILE);
        let before = std::fs::read_to_string(&folders).unwrap();
        for name in [paths::APPROVALS_FILE, paths::LOCAL_FILE] {
            spoil(&dir.path().join(name), false);
        }
        boot(dir.path());
        assert_eq!(std::fs::read_to_string(&folders).unwrap(), before);
    }

    #[test]
    fn device_battery_is_approved_and_not_on_the_taskbar() {
        // On a new PC, and next to the widgets of 0.6.0.
        let (updated, _) = with_now_playing_0_6_0();
        for dir in [tempfile::tempdir().unwrap(), updated] {
            let boot = boot(dir.path());
            let entry = &boot.widgets["device-battery"];
            assert_eq!(entry.blocked, None);
            let only_battery = Permissions {
                battery: true,
                load: false,
                ..Permissions::default()
            };
            assert_eq!(entry.approved, only_battery);
            let mut instances = boot.data.instances.iter();
            assert!(instances.all(|i| i.widget != "device-battery"));
        }
    }

    #[test]
    fn device_battery_runs_again_after_0_6_0_dropped_its_approval() {
        let dir = tempfile::tempdir().unwrap();
        boot(dir.path());
        // As 0.6.0 writes the file back: it does not know this field.
        let path = dir.path().join(paths::APPROVED_FOLDERS_FILE);
        let text = std::fs::read_to_string(&path).unwrap();
        let mut given: serde_json::Value = serde_json::from_str(&text).unwrap();
        let fields = given["device-battery"].as_object_mut().unwrap();
        assert_eq!(fields.remove("battery"), Some(json!(true)));
        std::fs::write(&path, given.to_string()).unwrap();
        for _ in 0..2 {
            let entry = &boot(dir.path()).widgets["device-battery"];
            assert_eq!(entry.blocked, None);
            assert!(entry.approved.battery);
        }
    }

    #[test]
    fn pc_load_is_approved_and_not_on_the_taskbar() {
        // On a new PC, and next to the widgets of 0.6.0.
        let (updated, _) = with_now_playing_0_6_0();
        for dir in [tempfile::tempdir().unwrap(), updated] {
            let boot = boot(dir.path());
            let entry = &boot.widgets["pc-load"];
            assert_eq!(entry.blocked, None);
            let only_load = Permissions {
                load: true,
                ..Permissions::default()
            };
            assert_eq!(entry.approved, only_load);
            assert_eq!(entry.manifest.refresh, 2);
            let mut instances = boot.data.instances.iter();
            assert!(instances.all(|i| i.widget != "pc-load"));
        }
    }

    #[test]
    fn pc_load_runs_again_after_0_6_0_dropped_its_approval() {
        let dir = tempfile::tempdir().unwrap();
        boot(dir.path());
        // As 0.6.0 writes the file back: it does not know this field.
        let path = dir.path().join(paths::APPROVED_FOLDERS_FILE);
        let text = std::fs::read_to_string(&path).unwrap();
        let mut given: serde_json::Value = serde_json::from_str(&text).unwrap();
        let fields = given["pc-load"].as_object_mut().unwrap();
        assert_eq!(fields.remove("load"), Some(json!(true)));
        std::fs::write(&path, given.to_string()).unwrap();
        for _ in 0..2 {
            let entry = &boot(dir.path()).widgets["pc-load"];
            assert_eq!(entry.blocked, None);
            assert!(entry.approved.load);
        }
    }

    #[test]
    fn rain_soon_is_approved_and_not_on_the_taskbar() {
        // On a new PC, and next to the widgets of 0.7.0.
        let updated = tempfile::tempdir().unwrap();
        boot(updated.path());
        std::fs::remove_dir_all(updated.path().join("widgets").join("rain-soon")).unwrap();
        let before = Approvals::load(updated.path());
        let mut approvals = before.clone();
        approvals.remove("rain-soon");
        approvals.save(updated.path(), &before).unwrap();
        for dir in [tempfile::tempdir().unwrap(), updated] {
            let boot = boot(dir.path());
            let entry = &boot.widgets["rain-soon"];
            assert_eq!(entry.blocked, None);
            let only_open_meteo = Permissions {
                network: vec![
                    "geocoding-api.open-meteo.com".into(),
                    "api.open-meteo.com".into(),
                ],
                ..Permissions::default()
            };
            assert_eq!(entry.approved, only_open_meteo);
            assert_eq!(entry.manifest.refresh, 300);
            let mut instances = boot.data.instances.iter();
            assert!(instances.all(|i| i.widget != "rain-soon"));
        }
    }

    #[test]
    fn countdown_needs_no_permission_and_is_not_on_the_taskbar() {
        // On a new PC, and next to the widgets of 0.6.0.
        let (updated, _) = with_now_playing_0_6_0();
        for dir in [tempfile::tempdir().unwrap(), updated] {
            let boot = boot(dir.path());
            let entry = &boot.widgets["countdown"];
            assert_eq!(entry.blocked, None);
            assert_eq!(entry.manifest.permissions, Permissions::default());
            let mut instances = boot.data.instances.iter();
            assert!(instances.all(|i| i.widget != "countdown"));
        }
    }

    #[test]
    fn approvals_go_when_the_widget_no_longer_asks() {
        let dir = tempfile::tempdir().unwrap();
        let place = user_folder(dir.path(), "w", "w", &[]);
        let all = Permissions {
            network: Vec::new(),
            media: true,
            battery: true,
            load: true,
        };
        let mut approvals = Approvals::default();
        approvals.set("w", &place, all);
        drop_unasked(&mut approvals, &load_widgets(dir.path()));
        assert_eq!(approvals.get("w", &place), Some(Permissions::default()));
    }

    #[test]
    fn now_playing_runs_when_only_websites_were_approved() {
        let dir = tempfile::tempdir().unwrap();
        boot(dir.path());
        forget_folders(dir.path());
        for _ in 0..2 {
            let entry = &boot(dir.path()).widgets["now-playing"];
            assert_eq!(entry.blocked, None);
            assert!(entry.approved.media);
        }
    }

    #[test]
    fn of_two_folders_the_one_0_5_0_used_keeps_its_approval() {
        let dir = tempfile::tempdir().unwrap();
        let widgets_dir = dir.path().join("widgets");
        // 0.5.0 used the first one; now the one named like the id goes first.
        user_folder(&widgets_dir, "alpha", "mine", &["a.example.com"]);
        user_folder(&widgets_dir, "mine", "mine", &["a.example.com"]);
        approved_by_0_5_0(dir.path(), "mine", &["a.example.com"]);
        for _ in 0..2 {
            let entry = &boot(dir.path()).widgets["mine"];
            assert_eq!(entry.dir, widgets_dir.join("mine"));
            assert_eq!(entry.blocked.as_deref(), Some(approvals::REVIEW_REASON));
        }
    }

    #[test]
    fn a_start_without_the_local_list_changes_no_approval() {
        for damaged in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            // Both folders exist: the one of Perchbar was there first.
            boot(dir.path());
            let (mine, allowed) = with_own_widget(dir.path(), "bitcoin-price");
            let list = dir.path().join(paths::LOCAL_FILE);
            let good = std::fs::read_to_string(&list).unwrap();
            assert_eq!(boot(dir.path()).widgets["bitcoin-price"].approved, allowed);
            spoil(&list, damaged);
            // The one of Perchbar runs for now.
            assert_eq!(boot(dir.path()).widgets["bitcoin-price"].blocked, None);
            if damaged {
                std::fs::remove_file(&list).unwrap();
            } else {
                std::fs::remove_dir(&list).unwrap();
            }
            std::fs::write(&list, good).unwrap();
            let entry = &boot(dir.path()).widgets["bitcoin-price"];
            assert_eq!(entry.dir, mine);
            assert_eq!(entry.blocked, None);
            assert_eq!(entry.approved, allowed);
        }
    }

    /// Makes the data folder one that only 0.5.0 or older used.
    fn forget_folders(data_dir: &Path) {
        for entry in std::fs::read_dir(data_dir).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("approved-folders") {
                std::fs::remove_file(entry.path()).unwrap();
            }
        }
    }

    /// What 0.5.0 writes when it approves `id`, next to what was there.
    fn approved_by_0_5_0(data_dir: &Path, id: &str, hosts: &[&str]) {
        let path = data_dir.join(paths::APPROVALS_FILE);
        let mut all: serde_json::Value = std::fs::read_to_string(&path)
            .map_or_else(|_| json!({}), |t| serde_json::from_str(&t).unwrap());
        all[id] = json!({ "network": hosts });
        std::fs::write(&path, all.to_string()).unwrap();
    }

    #[test]
    fn after_going_back_to_0_5_0_their_own_widget_cannot_see_what_is_playing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(boot(dir.path()).widgets["now-playing"].blocked, None);
        // 0.5.0 cannot read that widget, so they load their own with its id.
        let mine = user_folder(dir.path(), "mine", "now-playing", &[]);
        approved_by_0_5_0(dir.path(), "now-playing", &[]);
        let local = LocalFolders::from([("now-playing".to_string(), mine.clone())]);
        approvals::save_local(&dir.path().join(paths::LOCAL_FILE), &local).unwrap();
        let json = json!({"id": "now-playing", "name": "Mine", "formatVersion": 1, "permissions": {"media": true}});
        std::fs::write(mine.join("widget.json"), json.to_string()).unwrap();
        for _ in 0..2 {
            let entry = &boot(dir.path()).widgets["now-playing"];
            assert_eq!(entry.dir, mine);
            assert_eq!(entry.blocked.as_deref(), Some(approvals::REVIEW_REASON));
            assert!(!entry.approved.media);
        }
    }

    #[test]
    fn an_approval_does_not_count_for_another_folder() {
        let dir = tempfile::tempdir().unwrap();
        let widgets_dir = dir.path().join("widgets");
        let first = user_folder(&widgets_dir, "first", "mine", &["a.example.com"]);
        approved_by_0_5_0(dir.path(), "mine", &["a.example.com"]);
        assert_eq!(boot(dir.path()).widgets["mine"].blocked, None);
        std::fs::remove_dir_all(&first).unwrap();
        user_folder(&widgets_dir, "second", "mine", &["a.example.com"]);
        let entry = &boot(dir.path()).widgets["mine"];
        assert_eq!(entry.blocked.as_deref(), Some(approvals::REVIEW_REASON));
        assert!(entry.approved.network.is_empty());
    }

    #[test]
    fn approvals_of_0_5_0_stay_after_an_update() {
        let dir = tempfile::tempdir().unwrap();
        let (_, allowed) = with_own_widget(dir.path(), "mine");
        std::fs::remove_file(dir.path().join(paths::APPROVALS_FILE)).unwrap();
        forget_folders(dir.path());
        approved_by_0_5_0(dir.path(), "mine", &["mine.example.com"]);
        user_folder(
            &dir.path().join("widgets"),
            "copied",
            "copied",
            &["b.example.com"],
        );
        approved_by_0_5_0(dir.path(), "copied", &["b.example.com"]);
        for _ in 0..2 {
            let widgets = boot(dir.path()).widgets;
            assert_eq!(widgets["mine"].approved, allowed);
            assert!(widgets.values().all(|w| w.blocked.is_none()));
        }
    }

    #[test]
    fn their_own_widget_does_not_get_the_approval_of_a_bundled_one() {
        let dir = tempfile::tempdir().unwrap();
        with_own_widget(dir.path(), "bitcoin-price");
        std::fs::write(dir.path().join(paths::APPROVALS_FILE), "{ broken").unwrap();
        let entry = &boot(dir.path()).widgets["bitcoin-price"];
        assert_eq!(entry.blocked.as_deref(), Some(approvals::REVIEW_REASON));
        assert!(entry.approved.network.is_empty());
        assert_eq!(
            Approvals::load(dir.path()).get(
                "bitcoin-price",
                &dir.path().join("widgets").join("bitcoin-price")
            ),
            None
        );
    }

    #[test]
    fn a_folder_copied_by_hand_waits_for_allow() {
        for name in ["bitcoin-price", "another-name"] {
            let dir = tempfile::tempdir().unwrap();
            let widgets_dir = dir.path().join("widgets");
            let theirs = user_folder(&widgets_dir, name, "bitcoin-price", &["api.coinbase.com"]);
            // Also at a later start.
            for _ in 0..2 {
                let entry = &boot(dir.path()).widgets["bitcoin-price"];
                assert_eq!(entry.dir, theirs);
                assert_eq!(entry.blocked.as_deref(), Some(approvals::REVIEW_REASON));
                assert!(entry.approved.network.is_empty());
            }
        }
    }

    #[test]
    fn unchanged_bundled_widgets_are_approved_again_after_a_lost_file() {
        let dir = tempfile::tempdir().unwrap();
        let first = boot(dir.path());
        let widgets_dir = dir.path().join("widgets");
        // As 0.2.0 to 0.4.0 installed it, and with other line endings.
        let json = widgets_dir.join("bitcoin-price").join("widget.json");
        let text = std::fs::read_to_string(&json).unwrap();
        let old = text.replace(
            "https://raw.githubusercontent.com/bardesss/perchbar/main/schema/widget.schema.json",
            "https://perchbar.dev/schema/widget.schema.json",
        );
        assert_ne!(old, text);
        std::fs::write(&json, old.replace("\r\n", "\n")).unwrap();
        let js = widgets_dir.join("now-playing").join("widget.js");
        let text = std::fs::read_to_string(&js).unwrap().replace("\r\n", "\n");
        std::fs::write(&js, text.replace('\n', "\r\n")).unwrap();
        // These two were edited.
        let js = widgets_dir.join("current-weather").join("widget.js");
        let text = std::fs::read_to_string(&js).unwrap();
        std::fs::write(&js, text + "// mine").unwrap();
        let json = widgets_dir.join("rotating-prices").join("widget.json");
        let text = std::fs::read_to_string(&json).unwrap();
        std::fs::write(&json, text.replace("Rotating Prices", "My Prices")).unwrap();

        std::fs::write(dir.path().join(paths::APPROVALS_FILE), "{ broken").unwrap();
        std::fs::remove_file(dir.path().join(paths::APPROVED_FOLDERS_FILE)).unwrap();
        let again = boot(dir.path());
        for id in ["bitcoin-price", "world-clock", "now-playing"] {
            assert_eq!(again.widgets[id].blocked, None, "{id}");
            assert_eq!(again.widgets[id].approved, first.widgets[id].approved);
        }
        for id in ["current-weather", "rotating-prices"] {
            let entry = &again.widgets[id];
            assert_eq!(entry.blocked.as_deref(), Some(approvals::REVIEW_REASON));
        }
    }

    #[test]
    fn a_second_folder_with_the_same_id_never_replaces_the_bundled_one() {
        let dir = tempfile::tempdir().unwrap();
        boot(dir.path());
        let widgets_dir = dir.path().join("widgets");
        // One name before and one after it in the alphabet.
        for name in ["a-copy", "z-copy"] {
            user_folder(&widgets_dir, name, "now-playing", &[]);
        }
        let entry = &boot(dir.path()).widgets["now-playing"];
        assert_eq!(entry.dir, widgets_dir.join("now-playing"));
        assert!(entry.approved.media);
    }

    /// The files of Now Playing in 0.6.0.
    const NOW_PLAYING_0_6_0: [(&str, &str); 3] = [
        (
            "widget.json",
            include_str!("../tests/fixtures/now-playing-0.6.0/widget.json"),
        ),
        (
            "widget.js",
            include_str!("../tests/fixtures/now-playing-0.6.0/widget.js"),
        ),
        (
            "README.md",
            include_str!("../tests/fixtures/now-playing-0.6.0/README.md"),
        ),
    ];

    /// A data folder that has been started once, with the Now Playing of
    /// 0.6.0. Returns the folder of that widget too.
    fn with_now_playing_0_6_0() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        boot(dir.path());
        let place = dir.path().join("widgets").join("now-playing");
        for (name, text) in NOW_PLAYING_0_6_0 {
            std::fs::write(place.join(name), text).unwrap();
        }
        (dir, place)
    }

    fn files_in(dir: &Path) -> std::collections::BTreeMap<String, String> {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| {
                let text = std::fs::read_to_string(e.path()).unwrap();
                let name = e.file_name().to_string_lossy().into_owned();
                (name, text.replace("\r\n", "\n"))
            })
            .collect()
    }

    /// Whether `dir` has the file `name` as this version has it.
    fn is_new(dir: &Path, name: &str) -> bool {
        let new = bundled("now-playing").unwrap().file(name);
        files_in(dir)[name] == new.replace("\r\n", "\n")
    }

    const ALL_FILES: [&str; 3] = ["widget.json", "widget.js", "README.md"];

    #[test]
    fn an_unchanged_widget_of_an_earlier_release_is_renewed() {
        for crlf in [false, true] {
            let (dir, place) = with_now_playing_0_6_0();
            for (name, text) in NOW_PLAYING_0_6_0 {
                let text = text.replace("\r\n", "\n");
                let text = if crlf {
                    text.replace('\n', "\r\n")
                } else {
                    text
                };
                std::fs::write(place.join(name), text).unwrap();
            }
            std::fs::write(place.join("notes.txt"), "mine").unwrap();
            // A copy on the taskbar with settings, a width and a group.
            let path = dir.path().join(paths::INSTANCES_FILE);
            let mut data = instances::load(&path);
            let m = manifest::load(&place).unwrap();
            let id = data.new_instance(&m);
            let inst = data.instances.iter_mut().find(|i| i.id == id).unwrap();
            inst.settings.insert("cover".into(), json!(false));
            inst.max_width = Some(200);
            let members = vec![id.clone(), data.instances[0].id.clone()];
            data.order.retain(|o| !members.contains(o));
            data.order.push("grp-0000000a".into());
            data.groups.push(instances::Group {
                id: "grp-0000000a".into(),
                members,
                interval: 7,
            });
            instances::save(&path, &data).unwrap();
            let before = std::fs::read_to_string(&path).unwrap();
            let approved = Approvals::load(dir.path());

            for _ in 0..2 {
                let boot = boot(dir.path());
                for name in ALL_FILES {
                    assert!(is_new(&place, name), "{name}");
                }
                assert_eq!(files_in(&place)["notes.txt"], "mine");
                let entry = &boot.widgets["now-playing"];
                assert!(entry.manifest.settings.iter().any(|s| s.key == "hide"));
                // Nothing to allow again.
                assert_eq!(entry.blocked, None);
                assert!(entry.approved.media);
                assert!(Approvals::load(dir.path()) == approved);
                assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
                assert_eq!(boot.data.instances.len(), 3);
                assert_eq!(boot.data.groups, data.groups);
            }
            // Nothing is left of the renewal.
            let hidden = std::fs::read_dir(dir.path().join("widgets"))
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with('.'));
            assert_eq!(hidden.count(), 0);
        }
    }

    #[test]
    fn a_changed_widget_of_an_earlier_release_stays() {
        for changed in ["widget.json", "widget.js"] {
            let (dir, place) = with_now_playing_0_6_0();
            let text = std::fs::read_to_string(place.join(changed)).unwrap();
            std::fs::write(place.join(changed), text + "\n").unwrap();
            let before = files_in(&place);
            boot(dir.path());
            assert_eq!(files_in(&place), before, "{changed}");
        }
    }

    #[test]
    fn a_changed_readme_stays_but_the_widget_is_renewed() {
        let (dir, place) = with_now_playing_0_6_0();
        std::fs::write(place.join("README.md"), "my notes").unwrap();
        boot(dir.path());
        assert!(is_new(&place, "widget.json") && is_new(&place, "widget.js"));
        assert_eq!(files_in(&place)["README.md"], "my notes");
        // One that someone removed does not come back.
        let (dir, place) = with_now_playing_0_6_0();
        std::fs::remove_file(place.join("README.md")).unwrap();
        boot(dir.path());
        assert!(is_new(&place, "widget.json") && is_new(&place, "widget.js"));
        assert!(!place.join("README.md").exists());
    }

    #[test]
    fn a_renewal_that_stopped_halfway_is_finished() {
        for done in ALL_FILES {
            let (dir, place) = with_now_playing_0_6_0();
            let t = bundled("now-playing").unwrap();
            std::fs::write(place.join(done), t.file(done)).unwrap();
            let partial = dir.path().join("widgets").join(".now-playing.partial");
            std::fs::create_dir(&partial).unwrap();
            std::fs::write(partial.join("widget.js"), "half").unwrap();
            let boot = boot(dir.path());
            for name in ALL_FILES {
                assert!(is_new(&place, name), "{name} after {done:?}");
            }
            assert_eq!(boot.widgets["now-playing"].blocked, None);
            assert!(!partial.exists());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_renewal_that_fails_leaves_the_old_widget() {
        use std::os::windows::fs::OpenOptionsExt;
        for name in ["widget.json", "widget.js"] {
            let (dir, place) = with_now_playing_0_6_0();
            let before = files_in(&place);
            // Others may read it, but not replace it.
            let lock = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(place.join(name))
                .unwrap();
            let entry = &boot(dir.path()).widgets["now-playing"];
            assert_eq!(entry.blocked, None);
            assert_eq!(files_in(&place), before, "{name}");
            drop(lock);
            boot(dir.path());
            assert!(is_new(&place, "widget.json") && is_new(&place, "widget.js"));
        }
        // The widget does not use the README, so that one does not count.
        let (dir, place) = with_now_playing_0_6_0();
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(place.join("README.md"))
            .unwrap();
        boot(dir.path());
        assert!(is_new(&place, "widget.json") && is_new(&place, "widget.js"));
        assert!(!is_new(&place, "README.md"));
        drop(lock);
        boot(dir.path());
        assert!(is_new(&place, "README.md"));
        // Nowhere to write: a file is in the way of the new files.
        let (dir, place) = with_now_playing_0_6_0();
        let before = files_in(&place);
        std::fs::write(dir.path().join("widgets").join(".now-playing.partial"), "").unwrap();
        assert_eq!(boot(dir.path()).widgets["now-playing"].blocked, None);
        assert_eq!(files_in(&place), before);
    }

    #[test]
    fn their_own_widget_with_the_id_is_never_renewed() {
        // Loaded from a folder outside the widgets folder, and from the
        // folder of Perchbar itself.
        let (dir, place) = with_now_playing_0_6_0();
        let outside = dir.path().join("mine");
        std::fs::create_dir(&outside).unwrap();
        for (name, text) in NOW_PLAYING_0_6_0 {
            std::fs::write(outside.join(name), text).unwrap();
        }
        let before = files_in(&place);
        for own in [&outside, &place] {
            let local = LocalFolders::from([("now-playing".to_string(), own.clone())]);
            approvals::save_local(&dir.path().join(paths::LOCAL_FILE), &local).unwrap();
            boot(dir.path());
            assert_eq!(files_in(&outside), before);
            assert_eq!(files_in(&place), before);
        }
        // Nobody knows whose it is without the list.
        spoil(&dir.path().join(paths::LOCAL_FILE), true);
        boot(dir.path());
        assert_eq!(files_in(&place), before);

        // Another folder in the widgets folder.
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("widgets").join("copy");
        std::fs::create_dir_all(&other).unwrap();
        for (name, text) in NOW_PLAYING_0_6_0 {
            std::fs::write(other.join(name), text).unwrap();
        }
        boot(dir.path());
        assert_eq!(files_in(&other), before);
    }

    #[cfg(windows)]
    #[test]
    fn a_link_in_the_place_of_a_widget_is_not_followed() {
        let (dir, place) = with_now_playing_0_6_0();
        let theirs = dir.path().join("repo");
        std::fs::rename(&place, &theirs).unwrap();
        let before = files_in(&theirs);
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&place, &theirs])
            .output()
            .unwrap();
        assert!(made.status.success());
        assert!(boot(dir.path()).widgets.contains_key("now-playing"));
        assert_eq!(files_in(&theirs), before);
    }

    #[test]
    fn the_widget_that_comes_back_after_a_remove_is_renewed() {
        let (dir, place) = with_now_playing_0_6_0();
        let after = after_remove(dir.path(), "now-playing").unwrap();
        assert!(after.bundled);
        let mut approvals = Approvals::load(dir.path());
        approvals.remove("now-playing");
        // Not when it was this folder that they loaded as their own.
        let before = files_in(&place);
        let own = Some(place.as_path());
        bring_back(dir.path(), "now-playing", own, &mut approvals.clone()).unwrap();
        assert_eq!(files_in(&place), before);
        let elsewhere = dir.path().join("mine");
        let own = Some(elsewhere.as_path());
        let (m, found) = bring_back(dir.path(), "now-playing", own, &mut approvals)
            .unwrap()
            .unwrap();
        assert_eq!(found, place);
        assert!(m.settings.iter().any(|s| s.key == "hide"));
        assert!(is_new(&place, "widget.js"));
        assert!(approvals.get("now-playing", &place).unwrap().media);
    }

    #[test]
    fn an_old_widget_is_approved_again_after_a_lost_file() {
        // Also when it cannot be renewed.
        for stuck in [false, true] {
            let (dir, place) = with_now_playing_0_6_0();
            if stuck {
                let partial = dir.path().join("widgets").join(".now-playing.partial");
                std::fs::write(partial, "").unwrap();
            }
            std::fs::write(dir.path().join(paths::APPROVALS_FILE), "{ broken").unwrap();
            let entry = &boot(dir.path()).widgets["now-playing"];
            assert_eq!(entry.blocked, None);
            assert_eq!(is_new(&place, "widget.js"), !stuck);
        }
    }

    /// A widget of Perchbar that wanted one website, and wants more now.
    fn that_asks_for_more() -> Template {
        fn json(hosts: &[&str]) -> &'static str {
            let json = json!({"id": "w", "name": "W", "formatVersion": 1,
                "permissions": {"network": hosts, "media": hosts.len() > 1, "battery": hosts.len() > 1, "load": hosts.len() > 1}});
            json.to_string().leak()
        }
        let sum = |text: &str| -> &'static str { shipped::checksum(text).leak() };
        let record = |since, network: &'static [&'static str]| Shipped {
            since,
            network,
            media: network.len() > 1,
            battery: network.len() > 1,
            load: network.len() > 1,
            json: sum(json(network)),
            script: sum(""),
            readme: sum(""),
        };
        let new: &[&str] = &["a.example.com", "b.example.com"];
        Template {
            id: "w",
            files: vec![("widget.json", json(new)), ("widget.js", "")].leak(),
            shipped: vec![record("1.0.0", &["a.example.com"]), record("1.1.0", new)].leak(),
        }
    }

    #[test]
    fn a_renewed_widget_that_asks_for_more_waits_for_allow() {
        let t = that_asks_for_more();
        for lost in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let place = user_folder(dir.path(), "w", "w", &["a.example.com"]);
            let old = json!({"id": "w", "name": "W", "formatVersion": 1,
                "permissions": {"network": ["a.example.com"], "media": false, "battery": false, "load": false}});
            std::fs::write(place.join("widget.json"), old.to_string()).unwrap();
            let first = Permissions {
                network: vec!["a.example.com".into()],
                media: false,
                battery: false,
                load: false,
            };
            let mut approvals = Approvals::default();
            if !lost {
                approvals.set("w", &place, first.clone());
            }
            assert!(renew_one(dir.path(), &t).unwrap());
            // Also at later starts, when it has the new files already.
            for _ in 0..2 {
                approve_lost(&mut approvals, &place, &t);
                assert_eq!(approvals.get("w", &place), Some(first.clone()));
                let entry = &entries(load_widgets(dir.path()), &approvals)["w"];
                assert_eq!(entry.blocked.as_deref(), Some(approvals::REVIEW_REASON));
                assert_eq!(entry.approved, first);
                assert!(!renew_one(dir.path(), &t).unwrap());
            }
            // What the user allows stays.
            let all = t.manifest().unwrap().permissions;
            approvals.set("w", &place, all.clone());
            approve_lost(&mut approvals, &place, &t);
            assert_eq!(approvals.get("w", &place), Some(all));
        }
    }

    #[test]
    fn missing_template_is_skipped() {
        let mut data = Instances::default();
        assert!(seed_first_run(&mut data, &widgets(&["world-clock"])));
        assert_eq!(data.instances.len(), 1);
        assert!(!seed_first_run(&mut Instances::default(), &widgets(&[])));
    }
}
