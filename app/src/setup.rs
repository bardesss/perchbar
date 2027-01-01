//! First-run setup: the bundled widget templates and the default instances.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::approvals::{self, Approvals, LocalFolders};
use crate::instances::{self, Instances};
use crate::manifest::{self, Manifest, Permissions};
use crate::paths;
use crate::scheduler::WidgetEntry;
use crate::secrets::{self, SecretStore};

/// A widget folder compiled into the binary.
pub struct Template {
    pub id: &'static str,
    /// (file name, contents)
    pub files: &'static [(&'static str, &'static str)],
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
}

/// Widgets by id, with the folder each is in.
pub type Loaded = HashMap<String, (Arc<Manifest>, PathBuf)>;

macro_rules! template {
    ($id:literal) => {
        Template {
            id: $id,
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
    template!("bitcoin-price"),
    template!("world-clock"),
    template!("current-weather"),
    template!("rotating-prices"),
    template!("now-playing"),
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
    let free = BUNDLED.iter().filter(|t| !local.contains_key(t.id));
    install_missing(widgets_dir, free)
}

fn install_missing<'a>(
    widgets_dir: &Path,
    templates: impl Iterator<Item = &'a Template>,
) -> io::Result<Vec<&'static str>> {
    std::fs::create_dir_all(widgets_dir)?;
    let mut copied = Vec::new();
    let missing: Vec<&Template> = templates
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

/// Installed widgets by manifest id. Folders that fail to load, and folders
/// whose name starts with '.', are skipped. Of two with the same id, the one
/// named like the id wins: approvals are kept by id, and that is where
/// Perchbar puts its own.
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

/// Records the bundled templates' own permissions as approved: for the
/// templates just `copied`, and for those in `widgets` that have no approval
/// (the file was lost) and still hold the files of Perchbar. Any other folder
/// with such an id is someone's own widget and waits for review.
pub fn approve_bundled(approvals: &mut Approvals, widgets: &Loaded, copied: &[&str]) {
    for t in BUNDLED {
        let Some((_, dir)) = widgets.get(t.id) else {
            continue;
        };
        let lost = approvals.get(t.id).is_none() && holds_template(dir, t);
        if !copied.contains(&t.id) && !lost {
            continue;
        }
        if let Some(m) = t.manifest() {
            approvals.set(t.id, m.permissions);
        }
    }
}

/// Whether `dir` has the widget.json and widget.js of the template, as this
/// or an earlier version installed them. Releases so far differ only in
/// `$schema`, which does nothing; when a template changes, its older files
/// belong here too. Other files in the folder are not used by it.
fn holds_template(dir: &Path, t: &Template) -> bool {
    let json = |text: &str| {
        let mut json: serde_json::Value = serde_json::from_str(text).ok()?;
        json.as_object_mut()?.remove("$schema");
        Some(json)
    };
    let Ok(theirs) = std::fs::read_to_string(dir.join("widget.json")) else {
        return false;
    };
    let Ok(script) = manifest::read_script(dir) else {
        return false;
    };
    let lines = |text: &str| text.replace("\r\n", "\n");
    json(&theirs).is_some()
        && json(&theirs) == json(t.file("widget.json"))
        && lines(&script) == lines(t.file("widget.js"))
}

/// The name of the widget that comes with Perchbar under this id.
pub fn bundled_name(id: &str) -> Option<String> {
    let t = BUNDLED.iter().find(|t| t.id == id)?;
    Some(t.manifest()?.name)
}

/// What the widgets folder has under `id` once the user's own widget with
/// that id is gone: the one of Perchbar, installed and approved as on a
/// start, or another folder.
pub fn bring_back(
    data_dir: &Path,
    id: &str,
    approvals: &mut Approvals,
) -> Option<(Arc<Manifest>, PathBuf)> {
    let widgets_dir = data_dir.join(paths::WIDGETS_DIR);
    let template = BUNDLED.iter().filter(|t| t.id == id);
    let copied = install_missing(&widgets_dir, template).unwrap_or_else(|e| {
        log::warn!("cannot install the {id} template: {e}");
        Vec::new()
    });
    let mut widgets = load_widgets(&widgets_dir);
    widgets.retain(|other, _| other == id);
    approve_bundled(approvals, &widgets, &copied);
    widgets.remove(id)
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

/// Takes the media approval from every loaded widget that does not ask for
/// it. Perchbar 0.5.0 does not know that approval, so it may be left from
/// another widget with the same id. A widget that is not loaded keeps it.
fn drop_unasked_media(approvals: &mut Approvals, widgets: &Loaded) {
    for (id, (m, _)) in widgets {
        if let Some(approved) = approvals.get(id) {
            if approved.media && !m.permissions.media {
                let media = false;
                approvals.set(id, Permissions { media, ..approved });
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
            let approved = approvals.get(&id);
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
/// their permissions), loads the installed and local widgets, loads the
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
    } else {
        // Their approvals may be those of local widgets with the same id.
        for id in widgets.keys() {
            approvals.remove(id);
        }
    }
    approve_bundled(&mut approvals, &widgets, &copied);
    add_local(&mut widgets, &local.unwrap_or_default());
    drop_unasked_media(&mut approvals, &widgets);
    if let Err(e) = approvals.save(data_dir, &saved) {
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
                "now-playing"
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
                "now-playing"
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
                "current-weather",
                "now-playing",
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
            Permissions {
                network: vec!["evil.example.com".into()],
                media: true,
            },
        );
        approve_bundled(&mut approvals, &load_widgets(dir.path()), &copied);
        let btc = approvals.get("bitcoin-price").unwrap();
        assert_eq!(btc.network, ["api.coinbase.com"]);
        assert_eq!(approvals.get("world-clock"), Some(Permissions::default()));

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
        };
        let mut approvals = Approvals::default();
        approvals.set("mine", approved.clone());
        approvals.set("gone", approved.clone());
        approvals.save(dir.path(), &Approvals::default()).unwrap();

        // Installed by 0.5.0 under an id that had the approval before.
        assert_eq!(boot(dir.path()).widgets["mine"].blocked, None);
        let approvals = Approvals::load(dir.path());
        assert_eq!(approvals.get("mine").unwrap().network, ["a.example.com"]);
        assert!(!approvals.get("mine").unwrap().media);
        // Its folder may come back.
        assert_eq!(approvals.get("gone"), Some(approved));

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
            assert_eq!(saved.get("now-playing"), Some(only_media.clone()));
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
        };
        let mut approved = Approvals::default();
        approved.set(id, allowed.clone());
        approved.save(data_dir, &Approvals::default()).unwrap();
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
                Approvals::load(dir.path()).get("now-playing"),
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
        for damaged in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            boot(dir.path());
            let (_, allowed) = with_own_widget(dir.path(), "mine");
            let widgets_dir = dir.path().join("widgets");
            let hosts: Vec<&str> = allowed.network.iter().map(String::as_str).collect();
            user_folder(&widgets_dir, "copy", "mine", &hosts);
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
    fn their_own_widget_does_not_get_the_approval_of_a_bundled_one() {
        let dir = tempfile::tempdir().unwrap();
        with_own_widget(dir.path(), "bitcoin-price");
        std::fs::write(dir.path().join(paths::APPROVALS_FILE), "{ broken").unwrap();
        let entry = &boot(dir.path()).widgets["bitcoin-price"];
        assert_eq!(entry.blocked.as_deref(), Some(approvals::REVIEW_REASON));
        assert!(entry.approved.network.is_empty());
        assert_eq!(Approvals::load(dir.path()).get("bitcoin-price"), None);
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
        std::fs::remove_file(dir.path().join(paths::MEDIA_APPROVALS_FILE)).unwrap();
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

    #[test]
    fn missing_template_is_skipped() {
        let mut data = Instances::default();
        assert!(seed_first_run(&mut data, &widgets(&["world-clock"])));
        assert_eq!(data.instances.len(), 1);
        assert!(!seed_first_run(&mut Instances::default(), &widgets(&[])));
    }
}
