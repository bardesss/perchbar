//! The commands the settings window calls (Tauri IPC).
//!
//! Each command body is a plain function over `&AppState`, so tests drive
//! them with a scheduler on a fake runner and a temporary folder. The
//! `#[tauri::command]` wrappers in [`ipc`] only forward.
//!
//! Every change to the instance data starts from `snapshot()`, edits a copy,
//! normalizes it and hands it to `apply`. Ids from the page are checked
//! against the snapshot first; an unknown id is an error.
//!
//! Secret values never appear in `get_state`, in an error or in a log line.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::approvals::{self, Approvals, LocalFolders};
use crate::battery::Device;
use crate::display::{Block, Output};
use crate::instances::{Group, Instance, Instances};
use crate::logbook::{LogBook, LogLevel};
use crate::manifest::{self, Manifest, ManifestError, Permissions, SettingField, SettingKind};
use crate::paths::LOCAL_FILE;
use crate::prefs::{self, AppPrefs, Autostart, AutostartNote};
use crate::scheduler::{SchedulerHandle, WidgetEntry};
use crate::secrets::{self, SecretStore, SECRET_MAX_CHARS};
use crate::setup::{self, AfterRemove};
use crate::strip::model::SlotState;
use crate::strip::placement::Side;
use crate::strip::StripEvent;
use crate::update::{is_installed, UpdateService, UpdateView, Updates};
use crate::validate::{self, FieldError};

/// What a failed command tells the page. Never holds a secret value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandError {
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<FieldError>>,
}

impl CommandError {
    fn new(message: impl Into<String>) -> CommandError {
        CommandError {
            message: message.into(),
            fields: None,
        }
    }

    fn fields(message: impl Into<String>, fields: Vec<FieldError>) -> CommandError {
        CommandError {
            message: message.into(),
            fields: Some(fields),
        }
    }
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CommandError {}

pub type CommandResult<T> = Result<T, CommandError>;

/// Tells the strip about a setting that changed. Must not block.
pub type TellStrip = Box<dyn Fn(StripEvent) + Send + Sync>;

/// Asks how updating stands. None in the Store version. Must not block.
pub type AskUpdate = Box<dyn Fn() -> Option<UpdateView> + Send + Sync>;

/// Shared state behind the commands (Tauri managed state).
pub struct AppState {
    sched: SchedulerHandle,
    /// The one store on the secrets folder; the scheduler holds a clone.
    secrets: SecretStore,
    logbook: LogBook,
    autostart: Arc<dyn Autostart + Send + Sync>,
    /// The data folder: `app.json`, `storage\` and the log file live here.
    data_dir: PathBuf,
    /// Approvals and local folders. Held across a whole install, reload,
    /// approval or removal so those run one at a time; taken before the
    /// scheduler's lock, never while holding it.
    registry: Mutex<Registry>,
    /// Held while `app.json` is read, changed and written.
    prefs_lock: Mutex<()>,
    tell_strip: TellStrip,
    update_view: AskUpdate,
}

/// What the files with approvals and `local.json` hold, kept in step with
/// them.
#[derive(Debug, Clone, Default)]
struct Registry {
    approvals: Approvals,
    local: LocalFolders,
    /// local.json could not be read at startup: it is never overwritten.
    local_unreadable: bool,
}

/// How an id relates to local.json.
enum LocalKind {
    /// Registered from the folder local.json names.
    Registered(PathBuf),
    /// In local.json but not registered (folder missing or broken).
    Missing(PathBuf),
    /// Not in local.json, or the registered widget with this id comes from
    /// another folder.
    NotLocal,
}

/// Whether two folders are the same, comparing canonical forms.
pub(crate) fn same_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

impl Registry {
    fn kind(&self, widgets: &HashMap<String, WidgetEntry>, id: &str) -> LocalKind {
        let Some(dir) = self.local.get(id) else {
            return LocalKind::NotLocal;
        };
        match widgets.get(id) {
            None => LocalKind::Missing(dir.clone()),
            Some(e) if same_dir(&e.dir, dir) => LocalKind::Registered(dir.clone()),
            Some(_) => LocalKind::NotLocal,
        }
    }
}

/// A local widget whose folder is missing or broken: not registered, but
/// its instances and local.json entry are kept.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissingLocalView {
    pub id: String,
    pub folder: String,
    /// Both as in `WidgetView`.
    pub bundled: Option<String>,
    pub after_remove: Option<AfterRemove>,
}

/// What `inspect_folder` found in a folder. Nothing in it ran. All text
/// comes from the folder and is untrusted.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderReport {
    /// The folder, as it will be recorded.
    pub folder: String,
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub permissions: Permissions,
    /// Set when the id is a local widget whose folder is missing, or when
    /// instances of the id are left from a widget that is not loaded:
    /// installing takes them over (settings and saved secrets carry over).
    pub replaces: Option<ReplacedView>,
    /// Why the folder cannot be installed; empty when it can.
    pub errors: Vec<String>,
}

/// The widget an install would replace: a missing one, or one of Perchbar.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplacedView {
    /// Its old folder, when local.json names one.
    pub folder: Option<String>,
    /// The name of the widget of Perchbar whose place it takes, if it does.
    pub bundled: Option<String>,
    /// How many instances it takes over, hidden ones too.
    pub instances: usize,
    /// Whether any of them has a saved secret; for a widget of Perchbar also
    /// one that is still in instances.json or cannot be read. In the place of
    /// a widget of Perchbar these are deleted; else the new widget gets those
    /// that it has a setting for.
    pub secrets: bool,
}

/// One installed widget, as the page lists it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetView {
    pub id: String,
    pub name: String,
    pub description: String,
    pub author: String,
    pub version: String,
    pub settings: Vec<SettingField>,
    pub permissions: Permissions,
    /// What the manifest asks for beyond the approval (shown for review).
    pub added: Permissions,
    /// Blocked, and nothing was ever approved for it.
    pub first_review: bool,
    pub local: bool,
    pub blocked: Option<String>,
    pub folder: Option<String>,
    /// For a local widget: the name of the widget of Perchbar with the same
    /// id, which is not used.
    pub bundled: Option<String>,
    /// For a local widget: what is there once it is removed.
    pub after_remove: Option<AfterRemove>,
}

/// Where an instance is, in words the page can show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusView {
    /// `loading`, `ok`, `stale`, `error`, `hidden`, `blocked` or `hiding`:
    /// the widget keeps itself off the taskbar, and `message` is why.
    pub state: String,
    /// The first text block of the frame shown on the strip.
    pub text: Option<String>,
    pub message: Option<String>,
}

/// One instance. `settings` never holds a secret; `secrets_set` names the
/// secret keys that have a stored value.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceView {
    pub id: String,
    pub widget: String,
    pub settings: Map<String, Value>,
    pub secrets_set: Vec<String>,
    pub secrets_unreadable: bool,
    pub hidden: bool,
    pub max_width: Option<u32>,
    pub status: StatusView,
}

/// Everything the settings page shows.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateView {
    pub widgets: Vec<WidgetView>,
    /// Local widgets whose folder is missing or broken.
    pub missing_local: Vec<MissingLocalView>,
    /// The full path of local.json when it could not be read at startup:
    /// then no local widget is loaded.
    pub local_unreadable: Option<String>,
    pub instances: Vec<InstanceView>,
    pub groups: Vec<Group>,
    pub order: Vec<String>,
    pub autostart: bool,
    /// Why the switch for it cannot be used, if so.
    pub autostart_note: Option<AutostartNote>,
    /// Which end of the taskbar the strip sits at.
    pub side: Side,
    /// Extra room at that end, in DIPs.
    pub edge_offset: u32,
    /// Dots under a widget or group that rotates.
    pub show_dots: bool,
    /// Look for a new version once a day.
    pub check_updates: bool,
    /// Install it without asking.
    pub auto_update: bool,
    /// None when the Store does the updating.
    pub update: Option<UpdateView>,
    pub version: String,
    pub log_folder: String,
}

/// One log book line for the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogLineView {
    /// Local time, RFC 3339.
    pub at: String,
    /// `info`, `warn` or `error`.
    pub level: String,
    pub text: String,
}

/// A connected device for the page. No `Debug`, as [`Device`]: the name is
/// private.
#[derive(Serialize)]
pub struct BatteryDeviceView {
    pub name: String,
    /// As a widget gets it, such as `headset`.
    pub kind: &'static str,
    /// 0 to 100.
    pub level: u8,
}

impl From<Device> for BatteryDeviceView {
    fn from(d: Device) -> BatteryDeviceView {
        BatteryDeviceView {
            name: d.name,
            kind: d.kind.name(),
            level: d.level,
        }
    }
}

/// The devices a list can suggest. No `Debug`, as above.
#[derive(Serialize)]
pub struct BatteryDevicesView {
    /// False while no widget on the taskbar has them read. Then `devices` is
    /// empty, whatever is connected.
    pub reading: bool,
    pub devices: Vec<BatteryDeviceView>,
}

impl StatusView {
    fn plain(state: &str, message: Option<String>) -> StatusView {
        StatusView {
            state: state.to_string(),
            text: None,
            message,
        }
    }

    /// The status of an instance from its slot state.
    pub fn from_state(state: &SlotState) -> StatusView {
        if let Some(why) = state.hiding() {
            return StatusView::plain("hiding", Some(why.to_string()));
        }
        match state {
            SlotState::Loading => StatusView::plain("loading", None),
            SlotState::Ok(out) => StatusView {
                state: "ok".into(),
                text: first_text(out),
                message: None,
            },
            SlotState::Stale(out) => StatusView {
                state: "stale".into(),
                text: first_text(out),
                message: None,
            },
            SlotState::Error { message, last } => StatusView {
                state: "error".into(),
                text: last.as_ref().and_then(first_text),
                message: Some(message.clone()),
            },
        }
    }
}

/// The first text block of the first frame (the one the strip shows first).
fn first_text(out: &Output) -> Option<String> {
    fn find(b: &Block) -> Option<&str> {
        match b {
            Block::Text { value, .. } => Some(value),
            Block::Stack { top, bottom } => find(top).or_else(|| find(bottom)),
            _ => None,
        }
    }
    out.frames
        .first()?
        .blocks
        .iter()
        .find_map(find)
        .map(str::to_string)
}

fn level_name(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Info => "info",
        LogLevel::Warn => "warn",
        LogLevel::Error => "error",
    }
}

fn unknown_instance() -> CommandError {
    CommandError::new("This widget is no longer on the taskbar")
}

fn unknown_group() -> CommandError {
    CommandError::new("This group no longer exists")
}

fn unknown_widget() -> CommandError {
    CommandError::new("This widget is not installed")
}

fn find_instance<'a>(data: &'a Instances, id: &str) -> CommandResult<&'a Instance> {
    data.instances
        .iter()
        .find(|i| i.id == id)
        .ok_or_else(unknown_instance)
}

fn find_instance_mut<'a>(data: &'a mut Instances, id: &str) -> CommandResult<&'a mut Instance> {
    data.instances
        .iter_mut()
        .find(|i| i.id == id)
        .ok_or_else(unknown_instance)
}

/// `grp-` and 8 lowercase hex digits not used by any instance or group.
fn new_group_id(data: &Instances) -> String {
    loop {
        let id = format!("grp-{:08x}", rand::random::<u32>());
        let used =
            data.instances.iter().any(|i| i.id == id) || data.groups.iter().any(|g| g.id == id);
        if !used {
            return id;
        }
    }
}

/// Checks a group's new members: known instances, no repeats, not in a
/// group other than `own_group`.
fn check_members(
    data: &Instances,
    members: &[String],
    own_group: Option<&str>,
) -> CommandResult<()> {
    let mut seen = HashSet::new();
    for m in members {
        find_instance(data, m)?;
        if !seen.insert(m.as_str()) {
            return Err(CommandError::new("A widget can be in a group only once"));
        }
        let elsewhere = data
            .groups
            .iter()
            .any(|g| Some(g.id.as_str()) != own_group && g.members.contains(m));
        if elsewhere {
            return Err(CommandError::new("A widget can be in only one group"));
        }
    }
    Ok(())
}

impl AppState {
    pub fn new(
        sched: SchedulerHandle,
        secrets: SecretStore,
        logbook: LogBook,
        autostart: Arc<dyn Autostart + Send + Sync>,
        data_dir: PathBuf,
        tell_strip: TellStrip,
        update_view: AskUpdate,
    ) -> AppState {
        let installed: setup::Loaded = sched
            .widgets()
            .into_iter()
            .map(|(id, e)| (id, (e.manifest, e.dir)))
            .collect();
        AppState {
            sched,
            secrets,
            logbook,
            autostart,
            registry: Mutex::new({
                let local_path = data_dir.join(LOCAL_FILE);
                let (local, local_unreadable) = match approvals::load_local(&local_path) {
                    Ok(local) => (local, false),
                    Err(e) => {
                        log::warn!(
                            "cannot read {}: {e}; it will not be changed",
                            local_path.display()
                        );
                        (LocalFolders::new(), true)
                    }
                };
                let mut approvals = Approvals::load(&data_dir);
                // As at the start, also when that could not be saved.
                approvals.settle((!local_unreadable).then_some(&local), &installed);
                Registry {
                    approvals,
                    local,
                    local_unreadable,
                }
            }),
            prefs_lock: Mutex::new(()),
            tell_strip,
            update_view,
            data_dir,
        }
    }

    fn registry(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Refuses a change when a file of `reg` could not be read at startup.
    fn check_readable(&self, reg: &Registry) -> CommandResult<()> {
        let unreadable = if reg.local_unreadable {
            Some(LOCAL_FILE)
        } else {
            reg.approvals.unreadable()
        };
        if let Some(name) = unreadable {
            return Err(CommandError::new(format!(
                "Perchbar could not read {} at startup, so it does not change it. Restart Perchbar first. If this message stays, close Perchbar, fix or remove that file and start Perchbar.",
                self.data_dir.join(name).display()
            )));
        }
        Ok(())
    }

    /// Writes `next` over `prev` on disk: local.json first, then the
    /// approvals; if those fail, everything is put back.
    /// So a failure never leaves a new approval on disk. Files that could
    /// not be read at startup are never written.
    fn save_registry(&self, next: &Registry, prev: &Registry) -> CommandResult<()> {
        self.check_readable(prev)?;
        let local_path = self.data_dir.join(LOCAL_FILE);
        let failed = |what: &dyn std::fmt::Display, e: std::io::Error| {
            log::warn!("cannot save {what}: {e}");
            CommandError::new("Cannot save the widget list")
        };
        let local_changed = next.local != prev.local;
        if local_changed {
            approvals::save_local(&local_path, &next.local)
                .map_err(|e| failed(&local_path.display(), e))?;
        }
        if let Err(e) = next.approvals.save(&self.data_dir, &prev.approvals) {
            if local_changed {
                if let Err(e) = approvals::save_local(&local_path, &prev.local) {
                    log::warn!("cannot restore {}: {e}", local_path.display());
                }
            }
            return Err(failed(&"the approvals", e));
        }
        Ok(())
    }

    /// Edits the instance data under the scheduler's state lock, the one
    /// lock every edit (the strip's too) goes through. Nothing changes when
    /// `f` fails. `f` must not call into the scheduler.
    fn edit<T>(&self, f: impl FnOnce(&mut Instances) -> CommandResult<T>) -> CommandResult<T> {
        self.sched.try_edit(f)
    }

    /// The manifest of an installed widget.
    fn manifest(&self, widget: &str) -> CommandResult<Arc<Manifest>> {
        self.sched
            .widgets()
            .remove(widget)
            .map(|w| w.manifest)
            .ok_or_else(unknown_widget)
    }

    /// The instance's widget manifest, checking the instance exists.
    fn instance_manifest(&self, id: &str) -> CommandResult<Arc<Manifest>> {
        let widget = find_instance(&self.sched.snapshot(), id)?.widget.clone();
        self.manifest(&widget)
    }

    /// Checks that the instance exists and `key` is one of its secret fields.
    fn secret_field(&self, id: &str, key: &str) -> CommandResult<()> {
        let m = self.instance_manifest(id)?;
        let is_secret = m
            .settings
            .iter()
            .any(|f| f.key == key && f.kind == SettingKind::Secret);
        if is_secret {
            Ok(())
        } else {
            Err(CommandError::new("This widget has no such secret setting"))
        }
    }

    fn storage_file(&self, id: &str) -> PathBuf {
        self.data_dir.join("storage").join(format!("{id}.json"))
    }

    fn prefs_file(&self) -> PathBuf {
        self.data_dir.join("app.json")
    }

    /// The folder holding `perchbar.log` (the data folder).
    pub fn log_folder(&self) -> PathBuf {
        self.data_dir.clone()
    }

    pub fn get_state(&self) -> CommandResult<StateView> {
        let data = self.sched.snapshot();
        let entries = self.sched.widgets();
        let statuses = self.sched.statuses();
        let reg = self.registry().clone();

        let mut widgets: Vec<WidgetView> = entries
            .iter()
            .map(|(id, e)| {
                let folder = match reg.kind(&entries, id) {
                    LocalKind::Registered(dir) => Some(dir),
                    _ => None,
                };
                let first_review = e.blocked.is_some() && reg.approvals.get(id, &e.dir).is_none();
                let after = folder
                    .as_ref()
                    .and_then(|_| setup::after_remove(&self.data_dir, id));
                widget_view(id, e, folder.as_ref(), after, first_review)
            })
            .collect();
        let missing_local = reg
            .local
            .iter()
            .filter(|(id, _)| !entries.contains_key(*id))
            .map(|(id, dir)| {
                let after_remove = setup::after_remove(&self.data_dir, id);
                MissingLocalView {
                    id: id.clone(),
                    folder: dir.display().to_string(),
                    bundled: bundled_name(after_remove.as_ref()),
                    after_remove,
                }
            })
            .collect();
        widgets.sort_by(|a, b| {
            let by_name = a.name.to_lowercase().cmp(&b.name.to_lowercase());
            by_name.then_with(|| a.id.cmp(&b.id))
        });

        let instances = data
            .instances
            .iter()
            .map(|inst| {
                let entry = entries.get(&inst.widget);
                let secret_keys: HashSet<&str> = entry
                    .map(|e| {
                        e.manifest
                            .settings
                            .iter()
                            .filter(|f| f.kind == SettingKind::Secret)
                            .map(|f| f.key.as_str())
                            .collect()
                    })
                    .unwrap_or_default();
                // Without its manifest nothing tells which settings are
                // secret (an unmigrated one may sit in instances.json), so
                // an instance of a widget that is not installed shows none.
                let settings: Map<String, Value> = match entry {
                    Some(_) => inst
                        .settings
                        .iter()
                        .filter(|(k, _)| !secret_keys.contains(k.as_str()))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                    None => Map::new(),
                };
                // Only the key names leave this block; the values are dropped.
                let (secrets_set, secrets_unreadable) = {
                    let load = self.secrets.load(&inst.id);
                    let mut keys: Vec<String> = load.values.keys().cloned().collect();
                    keys.sort();
                    (keys, load.unreadable)
                };
                let status = if inst.hidden {
                    StatusView::plain("hidden", None)
                } else if let Some(reason) = entry.and_then(|e| e.blocked.clone()) {
                    StatusView::plain("blocked", Some(reason))
                } else if let Some(state) = statuses.get(&inst.id) {
                    StatusView::from_state(state)
                } else {
                    StatusView::plain("error", Some(unknown_widget().message))
                };
                InstanceView {
                    id: inst.id.clone(),
                    widget: inst.widget.clone(),
                    settings,
                    secrets_set,
                    secrets_unreadable,
                    hidden: inst.hidden,
                    max_width: inst.max_width,
                    status,
                }
            })
            .collect();

        let loaded = prefs::load(&self.prefs_file());
        let prefs = loaded.unwrap_or_else(|| AppPrefs::new(false));
        let place = prefs.place();
        let (autostart, autostart_note) = self.autostart.state();
        Ok(StateView {
            widgets,
            missing_local,
            local_unreadable: reg
                .local_unreadable
                .then(|| self.data_dir.join(LOCAL_FILE).display().to_string()),
            instances,
            groups: data.groups,
            order: data.order,
            autostart,
            autostart_note,
            side: place.side,
            edge_offset: place.offset,
            show_dots: prefs.show_dots,
            check_updates: prefs.check_updates,
            auto_update: prefs.auto_update,
            update: (self.update_view)(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            log_folder: self.log_folder().display().to_string(),
        })
    }

    pub fn add_instance(&self, widget: &str) -> CommandResult<String> {
        let m = self.manifest(widget)?;
        self.edit(|data| Ok(data.new_instance(&m)))
    }

    /// Removes the instance with its storage file, secrets and log book.
    pub fn remove_instance(&self, id: &str) -> CommandResult<()> {
        self.edit(|data| {
            find_instance(data, id)?;
            data.instances.retain(|i| i.id != id);
            Ok(())
        })?;
        self.forget_instance(id);
        Ok(())
    }

    /// Deletes a removed instance's secrets, storage file and log book.
    fn forget_instance(&self, id: &str) {
        if let Err(e) = self.secrets.remove_instance(id) {
            log::warn!("cannot remove the secrets of {id}: {e}");
        }
        self.logbook.remove(id);
        // A run still in flight saves its storage (and may log) when it
        // ends, so the rest waits until no run of the instance is going.
        let storage = self.storage_file(id);
        let logbook = self.logbook.clone();
        let owner = id.to_string();
        self.sched.when_idle(id, move || {
            if let Err(e) = std::fs::remove_file(&storage) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("cannot remove {}: {e}", storage.display());
                }
            }
            logbook.remove(&owner);
        });
    }

    pub fn update_settings(&self, id: &str, settings: &Map<String, Value>) -> CommandResult<()> {
        let m = self.instance_manifest(id)?;
        let secrets_set = self.secrets.keys_set(id);
        let clean = validate::settings(&m, settings, &secrets_set)
            .map_err(|fields| CommandError::fields("Some settings need fixing", fields))?;
        self.edit(|data| {
            find_instance_mut(data, id)?.settings = clean;
            Ok(())
        })
    }

    /// Stores a secret and runs the instance again so it is used.
    pub fn set_secret(&self, id: &str, key: &str, value: &str) -> CommandResult<()> {
        self.secret_field(id, key)?;
        if value.is_empty() {
            let message = "Enter a value, or remove the secret".to_string();
            let field = FieldError {
                key: key.to_string(),
                message: message.clone(),
            };
            return Err(CommandError::fields(message, vec![field]));
        }
        if value.chars().count() > SECRET_MAX_CHARS {
            let message = format!("Secrets are at most {SECRET_MAX_CHARS} characters");
            let field = FieldError {
                key: key.to_string(),
                message: message.clone(),
            };
            return Err(CommandError::fields(message, vec![field]));
        }
        self.secrets.set(id, key, value).map_err(|e| {
            log::warn!("cannot save a secret of {id}: {}", e.kind());
            CommandError::new("Cannot save the secret")
        })?;
        self.sched.refresh_now(id);
        Ok(())
    }

    /// Forgets a secret and runs the instance again without it.
    pub fn clear_secret(&self, id: &str, key: &str) -> CommandResult<()> {
        self.secret_field(id, key)?;
        self.secrets.clear(id, key).map_err(|e| {
            log::warn!("cannot remove a secret of {id}: {}", e.kind());
            CommandError::new("Cannot remove the secret")
        })?;
        self.sched.refresh_now(id);
        Ok(())
    }

    pub fn set_hidden(&self, id: &str, hidden: bool) -> CommandResult<()> {
        self.edit(|data| {
            if !data.set_hidden(id, hidden) {
                return Err(unknown_instance());
            }
            Ok(())
        })
    }

    pub fn set_max_width(&self, id: &str, max_width: Option<u32>) -> CommandResult<()> {
        let max_width = validate::max_width(max_width).map_err(CommandError::new)?;
        self.edit(|data| {
            find_instance_mut(data, id)?.max_width = max_width;
            Ok(())
        })
    }

    /// Sets the left-to-right order of instances and groups. Ids left out
    /// keep their place at the end.
    pub fn set_order(&self, order: &[String]) -> CommandResult<()> {
        // Checked before the lock the strip's Hide also takes.
        if order.len() > validate::ORDER_MAX_ENTRIES {
            return Err(CommandError::new("The order is too long"));
        }
        self.edit(|data| {
            let known: HashSet<&str> = data
                .instances
                .iter()
                .map(|i| i.id.as_str())
                .chain(data.groups.iter().map(|g| g.id.as_str()))
                .collect();
            for id in order {
                if !known.contains(id.as_str()) {
                    return Err(CommandError::new("The order names a widget that is gone"));
                }
            }
            data.order = order.to_vec();
            Ok(())
        })
    }

    /// Groups the instances where the first of them stood. Returns the
    /// group id.
    pub fn create_group(&self, members: &[String], interval: u32) -> CommandResult<String> {
        let interval = validate::group_interval(interval).map_err(CommandError::new)?;
        self.edit(|data| {
            check_members(data, members, None)?;
            if members.len() < 2 {
                return Err(CommandError::new("A group needs at least two widgets"));
            }
            let id = new_group_id(data);
            let at = data
                .order
                .iter()
                .position(|o| members.contains(o))
                .unwrap_or(data.order.len());
            data.order.retain(|o| !members.contains(o));
            let at = at.min(data.order.len());
            data.order.insert(at, id.clone());
            data.groups.push(Group {
                id: id.clone(),
                members: members.to_vec(),
                interval,
            });
            Ok(id)
        })
    }

    /// Replaces a group's members and interval. Instances dropped from it
    /// go right after the group.
    pub fn update_group(&self, id: &str, members: &[String], interval: u32) -> CommandResult<()> {
        let interval = validate::group_interval(interval).map_err(CommandError::new)?;
        self.edit(|data| {
            let g = data
                .groups
                .iter()
                .position(|g| g.id == id)
                .ok_or_else(unknown_group)?;
            check_members(data, members, Some(id))?;
            if members.is_empty() {
                return Err(CommandError::new("A group needs at least one widget"));
            }
            let dropped: Vec<String> = data.groups[g]
                .members
                .iter()
                .filter(|m| !members.contains(m))
                .cloned()
                .collect();
            data.groups[g].members = members.to_vec();
            data.groups[g].interval = interval;
            data.order
                .retain(|o| !members.contains(o) && !dropped.contains(o));
            let at = data
                .order
                .iter()
                .position(|o| o == id)
                .map_or(data.order.len(), |p| p + 1);
            data.order.splice(at..at, dropped);
            Ok(())
        })
    }

    /// Dissolves a group; its members take its place, in member order.
    pub fn ungroup(&self, id: &str) -> CommandResult<()> {
        self.edit(|data| {
            let g = data
                .groups
                .iter()
                .position(|g| g.id == id)
                .ok_or_else(unknown_group)?;
            let group = data.groups.remove(g);
            data.order.retain(|o| !group.members.contains(o));
            let at = data
                .order
                .iter()
                .position(|o| o == id)
                .unwrap_or(data.order.len());
            data.order.splice(at..at, group.members);
            data.order.retain(|o| o != id);
            Ok(())
        })
    }

    pub fn refresh_now(&self, id: &str) -> CommandResult<()> {
        find_instance(&self.sched.snapshot(), id)?;
        self.sched.refresh_now(id);
        Ok(())
    }

    pub fn get_logs(&self, id: &str) -> CommandResult<Vec<LogLineView>> {
        find_instance(&self.sched.snapshot(), id)?;
        Ok(self
            .logbook
            .lines(id)
            .into_iter()
            .map(|l| LogLineView {
                at: l.at.to_rfc3339(),
                level: level_name(l.level).to_string(),
                text: l.text,
            })
            .collect())
    }

    /// The connected devices, for a widget that may see them. Only looks at
    /// what is read already.
    pub fn get_battery_devices(&self, id: &str) -> CommandResult<BatteryDevicesView> {
        let widget = find_instance(&self.sched.snapshot(), id)?.widget.clone();
        let entry = self.sched.widgets().remove(&widget);
        if !entry.ok_or_else(unknown_widget)?.approved.battery {
            return Err(CommandError::new(
                "This widget may not see your Bluetooth devices",
            ));
        }
        let devices = self.sched.battery_devices();
        Ok(BatteryDevicesView {
            reading: devices.is_some(),
            devices: devices
                .unwrap_or_default()
                .into_iter()
                .map(Into::into)
                .collect(),
        })
    }

    /// Turns Start with Windows on or off, then records the choice.
    pub fn set_autostart(&self, on: bool) -> CommandResult<()> {
        self.autostart.set(on).map_err(|e| {
            log::warn!("cannot change Start with Windows: {e}");
            CommandError::new("Cannot change Start with Windows")
        })?;
        let guard = self.lock_prefs();
        let saved = self.edit_prefs(&guard, |p| p.autostart = on);
        saved.map(|_| ()).map_err(|_| {
            CommandError::new("Start with Windows changed, but the choice could not be saved")
        })
    }

    /// Saves the end of the taskbar the strip sits at and moves it there.
    pub fn set_side(&self, side: Side) -> CommandResult<()> {
        self.save_place(|p| p.side = side)
    }

    /// Saves the extra room at the strip's end and moves the strip.
    pub fn set_edge_offset(&self, dip: u32) -> CommandResult<()> {
        if dip > prefs::EDGE_OFFSET_MAX {
            return Err(CommandError::new("Use a whole number from 0 to 2000"));
        }
        self.save_place(|p| p.edge_offset = dip)
    }

    fn save_place(&self, change: impl FnOnce(&mut AppPrefs)) -> CommandResult<()> {
        // Held until the strip is told, so it hears the last saved value last.
        let guard = self.lock_prefs();
        let saved = self.edit_prefs(&guard, change);
        let prefs = saved.map_err(|_| CommandError::new("Cannot save the position"))?;
        (self.tell_strip)(StripEvent::Place(prefs.place()));
        Ok(())
    }

    /// Shows or hides the dots under widgets that rotate.
    pub fn set_show_dots(&self, on: bool) -> CommandResult<()> {
        // Held until the strip is told, as in `save_place`.
        let guard = self.lock_prefs();
        self.edit_prefs(&guard, |p| p.show_dots = on)
            .map_err(|_| CommandError::new("Cannot save the setting for the dots"))?;
        (self.tell_strip)(StripEvent::Dots(on));
        Ok(())
    }

    /// Turns the daily check on or off. Off takes automatic installing
    /// with it, in the same save.
    pub fn set_check_updates(&self, on: bool) -> CommandResult<()> {
        let guard = self.lock_prefs();
        self.save_update_setting(&guard, |p| {
            p.check_updates = on;
            p.auto_update &= on;
        })
    }

    /// Turns automatic installing on or off.
    pub fn set_auto_update(&self, on: bool) -> CommandResult<()> {
        let guard = self.lock_prefs();
        if on && prefs::load(&self.prefs_file()).is_some_and(|p| !p.check_updates) {
            return Err(CommandError::new("Turn on the daily check first"));
        }
        self.save_update_setting(&guard, |p| p.auto_update = on)
    }

    fn save_update_setting(
        &self,
        guard: &MutexGuard<'_, ()>,
        change: impl FnOnce(&mut AppPrefs),
    ) -> CommandResult<()> {
        let saved = self.edit_prefs(guard, change);
        saved
            .map(|_| ())
            .map_err(|_| CommandError::new("Cannot save the update setting"))
    }

    fn lock_prefs(&self) -> MutexGuard<'_, ()> {
        self.prefs_lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Changes `app.json` and keeps every other preference in it. Returns
    /// what was saved.
    fn edit_prefs(
        &self,
        _guard: &MutexGuard<'_, ()>,
        change: impl FnOnce(&mut AppPrefs),
    ) -> std::io::Result<AppPrefs> {
        let path = self.prefs_file();
        let loaded = prefs::load(&path);
        let mut prefs = loaded.unwrap_or_else(|| AppPrefs::new(self.autostart.enabled()));
        change(&mut prefs);
        prefs::save(&path, &prefs)
            .inspect_err(|e| log::warn!("cannot save {}: {e}", path.display()))?;
        Ok(prefs)
    }

    /// Reads a folder's `widget.json` and checks it could be installed.
    /// Runs nothing and changes nothing.
    pub fn inspect_folder(&self, path: &str) -> CommandResult<FolderReport> {
        let reg = self.registry();
        Ok(self.inspect(&reg, path).0)
    }

    /// The report, with the folder and manifest when they loaded.
    fn inspect(&self, reg: &Registry, path: &str) -> (FolderReport, Option<(PathBuf, Manifest)>) {
        let mut report = FolderReport {
            folder: path.to_string(),
            id: String::new(),
            name: String::new(),
            version: String::new(),
            author: String::new(),
            description: String::new(),
            permissions: Permissions::default(),
            replaces: None,
            errors: Vec::new(),
        };
        let folder = match canonical_folder(path) {
            Ok(f) => f,
            Err(message) => {
                report.errors.push(message);
                return (report, None);
            }
        };
        report.folder = folder.display().to_string();
        let m = match manifest::load(&folder) {
            Ok(m) => m,
            Err(e) => {
                report.errors.push(manifest_problem(&e));
                return (report, None);
            }
        };
        report.id = m.id.clone();
        report.name = m.name.clone();
        report.version = m.version.clone();
        report.author = m.author.clone();
        report.description = m.description.clone();
        report.permissions = m.permissions.clone();
        // An id is free when nothing is registered under it. A local
        // widget whose folder is missing may be pointed at a new folder.
        // One of Perchbar makes room for it, and comes back after a remove.
        let widgets = self.sched.widgets();
        let bundled = widgets
            .get(&m.id)
            .filter(|e| !same_dir(&e.dir, &folder))
            .and_then(|e| setup::bundled_place(&self.data_dir, &m.id, &e.dir));
        if widgets.contains_key(&m.id) && bundled.is_none() {
            let message = match reg.kind(&widgets, &m.id) {
                LocalKind::Registered(_) => format!(
                    "The widget \"{}\" is already loaded from a folder. Use Reload on it, or change the id in widget.json.",
                    m.id
                ),
                _ => format!(
                    "A widget with the id \"{}\" is already installed. Change the id in widget.json.",
                    m.id
                ),
            };
            report.errors.push(message);
            return (report, None);
        }
        // The id is not registered here. Its instances, if any, carry over
        // with their settings and saved secrets, so taking them over needs
        // the explicit replace: both for a local widget whose folder is
        // missing and for instances whose widget failed to load and is not
        // in local.json.
        let mut instances = self.sched.snapshot().instances;
        instances.retain(|i| i.widget == m.id);
        let old = match reg.kind(&widgets, &m.id) {
            LocalKind::Missing(old) if same_dir(&old, &folder) => None,
            LocalKind::Missing(old) => Some(Some(old)),
            _ if bundled.is_some() || !instances.is_empty() => Some(None),
            _ => None,
        };
        if let Some(old) = old {
            let replaced = widgets.get(&m.id).filter(|_| bundled.is_some());
            let has_secret = |i: &Instance| {
                let stored = self.secrets.load(&i.id);
                let deleted = |e: &WidgetEntry| {
                    stored.unreadable || secrets::has_leftover(&i.settings, &e.manifest)
                };
                !stored.values.is_empty() || replaced.is_some_and(deleted)
            };
            report.replaces = Some(ReplacedView {
                folder: old.map(|o| o.display().to_string()),
                bundled,
                instances: instances.len(),
                secrets: instances.iter().any(has_secret),
            });
        }
        (report, Some((folder, m)))
    }

    /// Installs the folder as a local widget, used in place, and approves
    /// its permissions. `shown` is what the user reviewed: if the folder
    /// now asks for anything more, nothing is installed. Pointing a missing
    /// local widget, or instances left from a widget that is not loaded, at
    /// this folder needs `replace`, and so does taking the place of a widget
    /// of Perchbar. The saved secrets of that one are deleted: they were not
    /// entered for this widget.
    /// Returns the id.
    pub fn install_local(
        &self,
        path: &str,
        shown: &Permissions,
        replace: bool,
    ) -> CommandResult<String> {
        let mut reg = self.registry();
        let (report, loaded) = self.inspect(&reg, path);
        let Some((folder, m)) = loaded else {
            let first = report.errors.into_iter().next();
            return Err(CommandError::new(
                first.unwrap_or_else(|| "This folder cannot be installed".into()),
            ));
        };
        if !approvals::is_within(&m.permissions, shown) {
            return Err(permissions_changed());
        }
        if report.replaces.is_some() && !replace {
            return Err(CommandError::new(format!(
                "This folder would replace the widget \"{}\" and take over its widgets on the taskbar. Review it again and confirm the replace.",                m.id
            )));
        }
        let id = m.id.clone();
        if report.replaces.is_some_and(|r| r.bundled.is_some()) {
            self.check_readable(&reg)?;
            // Before anything is saved: a key that is lost when that fails is
            // better than one that the new widget gets. First those that could
            // not be stored and are still in instances.json. The manifest of
            // the one of Perchbar tells which settings they are.
            let old = self.manifest(&id)?;
            let taken = self.edit(|data| {
                let mut taken = Vec::new();
                for inst in data.instances.iter_mut().filter(|i| i.widget == id) {
                    let keys = secrets::take_leftovers(&mut inst.settings, &old);
                    taken.push((inst.id.clone(), keys));
                }
                Ok(taken)
            })?;
            if !self.sched.save_now(SAVE_WAIT) {
                // The one of Perchbar stays, with its keys.
                self.edit(|data| {
                    for (inst, keys) in taken {
                        if let Ok(inst) = find_instance_mut(data, &inst) {
                            inst.settings.extend(keys);
                        }
                    }
                    Ok(())
                })?;
                return Err(CommandError::new(
                    "Cannot save your taskbar, so the widget of Perchbar is not replaced",
                ));
            }
            for inst in self.sched.snapshot().instances {
                if inst.widget == id {
                    self.secrets.remove_instance(&inst.id).map_err(|e| {
                        log::warn!("cannot remove the secrets of {}: {e}", inst.id);
                        CommandError::new(
                            "Cannot delete the saved API keys of the widget of Perchbar, so it is not replaced",
                        )
                    })?;
                }
            }
        }
        let mut next = reg.clone();
        next.approvals.set(&id, &folder, m.permissions.clone());
        next.local.insert(id.clone(), folder.clone());
        self.save_registry(&next, &reg)?;
        *reg = next;
        let approved = reg.approvals.get(&id, &folder);
        let entry = approvals::entry(Arc::new(m), folder, approved.as_ref());
        self.sched.upsert_widget(&id, entry);
        log::info!("installed local widget {id}");
        Ok(id)
    }

    /// Reads a local widget's folder again. Permissions within its approval
    /// take effect at once; more than that wait for review. A folder that
    /// fails to load leaves the widget as it was.
    pub fn reload_widget(&self, id: &str) -> CommandResult<()> {
        let reg = self.registry();
        let folder = match reg.kind(&self.sched.widgets(), id) {
            LocalKind::Registered(dir) | LocalKind::Missing(dir) => dir,
            LocalKind::NotLocal => return Err(not_local()),
        };
        let m = manifest::load(&folder)
            .map_err(|e| CommandError::new(format!("Cannot reload: {}", manifest_problem(&e))))?;
        if m.id != id {
            return Err(CommandError::new(format!(
                "widget.json now has the id \"{}\". Change it back to \"{id}\", or remove this widget and load the folder again.",
                m.id
            )));
        }
        let approved = reg.approvals.get(id, &folder);
        let entry = approvals::entry(Arc::new(m), folder, approved.as_ref());
        if entry.blocked.is_some() {
            log::info!("{id} asks for new permissions; waiting for review");
        }
        self.sched.upsert_widget(id, entry);
        Ok(())
    }

    /// Approves the widget's current permissions and lets it run. `shown`
    /// is what the user reviewed; if the widget asks for more, nothing is
    /// approved.
    pub fn approve_permissions(&self, id: &str, shown: &Permissions) -> CommandResult<()> {
        let mut reg = self.registry();
        let current = self.sched.widgets().remove(id).ok_or_else(unknown_widget)?;
        let asked = current.manifest.permissions.clone();
        if !approvals::is_within(&asked, shown) {
            return Err(permissions_changed());
        }
        let mut next = reg.clone();
        next.approvals.set(id, &current.dir, asked.clone());
        self.save_registry(&next, &reg)?;
        *reg = next;
        let entry = approvals::entry(current.manifest, current.dir, Some(&asked));
        self.sched.upsert_widget(id, entry);
        log::info!("approved the permissions of {id}");
        Ok(())
    }

    /// Undoes a remove that could not be saved: `removed` were taken out of
    /// `before`, which gave `after`.
    fn put_back(
        &self,
        before: Instances,
        after: Instances,
        removed: Vec<Instance>,
    ) -> CommandResult<()> {
        self.edit(|data| {
            if *data == after {
                *data = before;
            } else {
                // Something else changed meanwhile: they go to the end.
                data.instances.extend(removed);
            }
            Ok(())
        })
    }

    /// Removes a local widget and every instance of it (with their secrets,
    /// storage and log books). The user's folder is left alone. What else has
    /// that id, such as a widget of Perchbar, can be used from then on. When
    /// something cannot be saved, everything is put back.
    pub fn remove_widget(&self, id: &str) -> CommandResult<()> {
        let mut reg = self.registry();
        let registered = match reg.kind(&self.sched.widgets(), id) {
            LocalKind::Registered(_) => true,
            LocalKind::Missing(_) => false,
            LocalKind::NotLocal => return Err(not_local()),
        };
        let mut next = reg.clone();
        next.local.remove(id);
        next.approvals.remove(id);
        let own = reg.local.get(id).map(|d| d.as_path());
        let other =
            setup::bring_back(&self.data_dir, id, own, &mut next.approvals).map_err(|e| {
                log::warn!("cannot install the {id} template: {e}");
                CommandError::new(
                    "Cannot put back the widget of Perchbar with this id, so yours is not removed. Is the disk full?",
                )
            })?;
        // The taskbar goes first: when Perchbar stops halfway, no other widget
        // gets the places and settings of this one.
        let known = self.sched.widgets().into_keys().collect();
        let (before, after) = self.edit(|data| {
            let before = data.clone();
            data.instances.retain(|i| i.widget != id);
            // What the edit makes of it, to see later whether it changed.
            data.normalize(&known);
            Ok((before, data.clone()))
        })?;
        let removed: Vec<Instance> = before
            .instances
            .iter()
            .filter(|i| i.widget == id)
            .cloned()
            .collect();
        // Also when there are none: an earlier save may have failed.
        let saved = if self.sched.flush_saves(SAVE_WAIT) {
            self.save_registry(&next, &reg)
        } else {
            Err(CommandError::new(
                "Cannot save your taskbar, so the widget is not removed",
            ))
        };
        if let Err(e) = saved {
            self.put_back(before, after, removed)?;
            if !self.sched.flush_saves(SAVE_WAIT) {
                return Err(CommandError::new(
                    "Cannot save your taskbar, so the widget is not removed. Free up disk space before you close Perchbar, or it may forget this widget and its settings.",
                ));
            }
            return Err(e);
        }
        *reg = next;
        for inst in &removed {
            self.forget_instance(&inst.id);
        }
        log::info!("removed local widget {id}");
        if let Some((m, dir)) = other {
            let approved = reg.approvals.get(id, &dir);
            let entry = approvals::entry(m, dir, approved.as_ref());
            self.sched.upsert_widget(id, entry);
        } else if registered {
            self.sched.remove_widget(id);
        }
        Ok(())
    }
}

fn not_local() -> CommandError {
    CommandError::new("Only widgets loaded from a folder can be reloaded or removed")
}

fn permissions_changed() -> CommandError {
    CommandError::new("The widget's permissions changed since they were shown. Review them again.")
}

/// A manifest problem in words for the page.
fn manifest_problem(e: &ManifestError) -> String {
    match e {
        ManifestError::Io(io) if io.kind() == std::io::ErrorKind::NotFound => {
            "There is no widget.json in this folder".into()
        }
        ManifestError::Io(_) => "Cannot read widget.json".into(),
        other => format!("widget.json: {other}"),
    }
}

/// The absolute folder `path` names, without the `\\?\` prefix when the
/// plain form means the same.
fn canonical_folder(path: &str) -> Result<PathBuf, String> {
    let p = Path::new(path);
    if path.is_empty() || !p.is_absolute() {
        return Err("Pick a folder".into());
    }
    let canonical = std::fs::canonicalize(p).map_err(|_| "Cannot open this folder".to_string())?;
    if !canonical.is_dir() {
        return Err("This is not a folder".into());
    }
    Ok(simplify(canonical))
}

fn simplify(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy().into_owned();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p,
    }
}

/// How long a remove waits until the taskbar is saved.
const SAVE_WAIT: Duration = Duration::from_secs(5);

/// The widget of Perchbar that a local one keeps from being used.
fn bundled_name(after_remove: Option<&AfterRemove>) -> Option<String> {
    let other = after_remove.filter(|a| a.bundled)?;
    Some(other.name.clone())
}

fn widget_view(
    id: &str,
    e: &WidgetEntry,
    folder: Option<&PathBuf>,
    after_remove: Option<AfterRemove>,
    first_review: bool,
) -> WidgetView {
    let m = &e.manifest;
    let added = if e.blocked.is_some() {
        approvals::added(&m.permissions, &e.approved)
    } else {
        Permissions::default()
    };
    WidgetView {
        id: id.to_string(),
        name: m.name.clone(),
        description: m.description.clone(),
        author: m.author.clone(),
        version: m.version.clone(),
        settings: m.settings.clone(),
        permissions: m.permissions.clone(),
        added,
        first_review,
        local: folder.is_some(),
        blocked: e.blocked.clone(),
        folder: folder.map(|f| f.display().to_string()),
        bundled: bundled_name(after_remove.as_ref()),
        after_remove,
    }
}

/// Checks for a new version and waits for the answer, which is in the state
/// view. `updates` is None in the Store version.
pub async fn check_for_updates(updates: Option<&UpdateService>) -> CommandResult<()> {
    updates.ok_or_else(store_updates)?.check_now().await;
    Ok(())
}

/// Installs the newest version. Returns when nothing was installed; why is in
/// the state view. Only for a normal run of the installed Perchbar, `exe`: any
/// other would replace the one the user has.
pub async fn install_update(
    how: Updates,
    exe: Option<&Path>,
    updates: Option<&UpdateService>,
) -> CommandResult<()> {
    let updates = updates.ok_or_else(store_updates)?;
    match how {
        Updates::Off => return Err(store_updates()),
        Updates::OnlyByHand => {
            return Err(CommandError::new(
                "Updates cannot be installed in a test run",
            ))
        }
        Updates::Daily if !exe.is_some_and(is_installed) => {
            return Err(CommandError::new(
                "Only an installed Perchbar can update itself",
            ))
        }
        Updates::Daily => updates.install_now().await,
    }
    Ok(())
}

fn store_updates() -> CommandError {
    CommandError::new("Updates come from the Microsoft Store")
}

/// The page with the release notes of the version that was found.
fn release_notes_url(updates: Option<&UpdateService>) -> CommandResult<String> {
    let found = updates.ok_or_else(store_updates)?.view().version;
    let version = found.ok_or_else(|| CommandError::new("There is no new version"))?;
    Ok(format!(
        "https://github.com/bardesss/perchbar/releases/tag/v{version}"
    ))
}

/// Opens the release notes of the found version in the browser. Like
/// [`open_log_folder`] it starts Explorer, with nothing the page sent.
pub fn open_release_notes(updates: Option<&UpdateService>) -> CommandResult<()> {
    let url = release_notes_url(updates)?;
    explorer(url.as_ref()).map_err(|e| {
        log::warn!("cannot open {url}: {e}");
        CommandError::new("Cannot open the release notes")
    })
}

/// Has Explorer open `target`. Never call it with anything the page sent.
fn explorer(target: &std::ffi::OsStr) -> std::io::Result<()> {
    // A full path, so no explorer.exe planted next to Perchbar is started.
    let windows = std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    std::process::Command::new(windows.join("explorer.exe"))
        .arg(target)
        .spawn()
        .map(drop)
}

/// Opens the folder holding the log file in Explorer. Only this and
/// [`open_release_notes`] start a process; neither passes anything the page
/// sent.
pub fn open_log_folder() -> CommandResult<()> {
    let log_file = crate::paths::log_file();
    let folder = log_file
        .parent()
        .ok_or_else(|| CommandError::new("No log folder"))?;
    if let Err(e) = std::fs::create_dir_all(folder) {
        log::warn!("cannot create {}: {e}", folder.display());
    }
    explorer(folder.as_os_str()).map_err(|e| {
        log::warn!("cannot open {}: {e}", folder.display());
        CommandError::new("Cannot open the log folder")
    })
}

/// The `#[tauri::command]` wrappers. They only forward to `AppState`.
pub mod ipc {
    use super::*;
    use tauri::{Manager, State};

    #[tauri::command(async)]
    pub fn get_state(state: State<'_, AppState>) -> CommandResult<StateView> {
        state.get_state()
    }

    #[tauri::command(async)]
    pub fn add_instance(state: State<'_, AppState>, widget: String) -> CommandResult<String> {
        state.add_instance(&widget)
    }

    #[tauri::command(async)]
    pub fn remove_instance(state: State<'_, AppState>, id: String) -> CommandResult<()> {
        state.remove_instance(&id)
    }

    #[tauri::command(async)]
    pub fn update_settings(
        state: State<'_, AppState>,
        id: String,
        settings: Map<String, Value>,
    ) -> CommandResult<()> {
        state.update_settings(&id, &settings)
    }

    #[tauri::command(async)]
    pub fn set_secret(
        state: State<'_, AppState>,
        id: String,
        key: String,
        value: String,
    ) -> CommandResult<()> {
        state.set_secret(&id, &key, &value)
    }

    #[tauri::command(async)]
    pub fn clear_secret(state: State<'_, AppState>, id: String, key: String) -> CommandResult<()> {
        state.clear_secret(&id, &key)
    }

    #[tauri::command(async)]
    pub fn set_hidden(state: State<'_, AppState>, id: String, hidden: bool) -> CommandResult<()> {
        state.set_hidden(&id, hidden)
    }

    #[tauri::command(async)]
    pub fn set_max_width(
        state: State<'_, AppState>,
        id: String,
        max_width: Option<u32>,
    ) -> CommandResult<()> {
        state.set_max_width(&id, max_width)
    }

    #[tauri::command(async)]
    pub fn set_order(state: State<'_, AppState>, order: Vec<String>) -> CommandResult<()> {
        state.set_order(&order)
    }

    #[tauri::command(async)]
    pub fn create_group(
        state: State<'_, AppState>,
        members: Vec<String>,
        interval: u32,
    ) -> CommandResult<String> {
        state.create_group(&members, interval)
    }

    #[tauri::command(async)]
    pub fn update_group(
        state: State<'_, AppState>,
        id: String,
        members: Vec<String>,
        interval: u32,
    ) -> CommandResult<()> {
        state.update_group(&id, &members, interval)
    }

    #[tauri::command(async)]
    pub fn ungroup(state: State<'_, AppState>, id: String) -> CommandResult<()> {
        state.ungroup(&id)
    }

    #[tauri::command(async)]
    pub fn refresh_now(state: State<'_, AppState>, id: String) -> CommandResult<()> {
        state.refresh_now(&id)
    }

    #[tauri::command(async)]
    pub fn get_logs(state: State<'_, AppState>, id: String) -> CommandResult<Vec<LogLineView>> {
        state.get_logs(&id)
    }

    #[tauri::command(async)]
    pub fn get_battery_devices(
        state: State<'_, AppState>,
        id: String,
    ) -> CommandResult<BatteryDevicesView> {
        state.get_battery_devices(&id)
    }

    #[tauri::command(async)]
    pub fn set_autostart(state: State<'_, AppState>, on: bool) -> CommandResult<()> {
        state.set_autostart(on)
    }

    #[tauri::command(async)]
    pub fn set_side(state: State<'_, AppState>, side: Side) -> CommandResult<()> {
        state.set_side(side)
    }

    #[tauri::command(async)]
    pub fn set_edge_offset(state: State<'_, AppState>, dip: u32) -> CommandResult<()> {
        state.set_edge_offset(dip)
    }

    #[tauri::command(async)]
    pub fn set_show_dots(state: State<'_, AppState>, on: bool) -> CommandResult<()> {
        state.set_show_dots(on)
    }

    #[tauri::command(async)]
    pub fn set_check_updates(state: State<'_, AppState>, on: bool) -> CommandResult<()> {
        state.set_check_updates(on)
    }

    #[tauri::command(async)]
    pub fn set_auto_update(state: State<'_, AppState>, on: bool) -> CommandResult<()> {
        state.set_auto_update(on)
    }

    /// None in the Store version, which has no update service.
    fn updates<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Option<Arc<UpdateService>> {
        app.try_state::<Arc<UpdateService>>()
            .map(|s| s.inner().clone())
    }

    #[tauri::command]
    pub async fn check_for_updates<R: tauri::Runtime>(
        app: tauri::AppHandle<R>,
    ) -> CommandResult<()> {
        super::check_for_updates(updates(&app).as_deref()).await
    }

    #[tauri::command]
    pub async fn install_update<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> CommandResult<()> {
        let how = app.try_state::<Updates>().map_or(Updates::Off, |s| *s);
        let exe = std::env::current_exe().ok();
        super::install_update(how, exe.as_deref(), updates(&app).as_deref()).await
    }

    #[tauri::command(async)]
    pub fn open_release_notes<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> CommandResult<()> {
        super::open_release_notes(updates(&app).as_deref())
    }

    /// Ends Perchbar, as "Quit Perchbar" in the strip's menu does.
    #[tauri::command]
    pub fn quit_app<R: tauri::Runtime>(app: tauri::AppHandle<R>) {
        log::info!("quit requested from the settings window");
        app.exit(0);
    }

    #[tauri::command(async)]
    pub fn open_log_folder() -> CommandResult<()> {
        super::open_log_folder()
    }

    #[tauri::command(async)]
    pub fn inspect_folder(state: State<'_, AppState>, path: String) -> CommandResult<FolderReport> {
        state.inspect_folder(&path)
    }

    #[tauri::command(async)]
    pub fn install_local(
        state: State<'_, AppState>,
        path: String,
        permissions: Permissions,
        replace: bool,
    ) -> CommandResult<String> {
        state.install_local(&path, &permissions, replace)
    }

    #[tauri::command(async)]
    pub fn reload_widget(state: State<'_, AppState>, id: String) -> CommandResult<()> {
        state.reload_widget(&id)
    }

    #[tauri::command(async)]
    pub fn approve_permissions(
        state: State<'_, AppState>,
        id: String,
        permissions: Permissions,
    ) -> CommandResult<()> {
        state.approve_permissions(&id, &permissions)
    }

    #[tauri::command(async)]
    pub fn remove_widget(state: State<'_, AppState>, id: String) -> CommandResult<()> {
        state.remove_widget(&id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approvals::{load_local, Approvals, LocalFolders, REVIEW_REASON};
    use crate::battery::fake::{device, FakeBattery};
    use crate::battery::Kind;
    use crate::display::{Color, Frame, TextSize};
    use crate::sandbox::{HttpClient, HttpFuture, HttpRequest, RunError};
    use crate::scheduler::{Runner, Scheduler, Sources};
    use crate::strip::placement::Place;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct NoHttp;
    impl HttpClient for NoHttp {
        fn send(&self, _req: HttpRequest) -> HttpFuture<'_> {
            Box::pin(std::future::pending())
        }
    }

    #[derive(Default)]
    struct FakeAutostart {
        on: AtomicBool,
        note: Mutex<Option<AutostartNote>>,
        asked: AtomicUsize,
    }
    impl Autostart for FakeAutostart {
        fn enabled(&self) -> bool {
            self.state().0
        }
        fn state(&self) -> (bool, Option<AutostartNote>) {
            self.asked.fetch_add(1, Ordering::SeqCst);
            (self.on.load(Ordering::SeqCst), *self.note.lock().unwrap())
        }
        fn set(&self, on: bool) -> std::io::Result<()> {
            self.on.store(on, Ordering::SeqCst);
            Ok(())
        }
    }

    fn out(text: &str) -> Output {
        Output {
            frames: vec![Frame {
                blocks: vec![Block::Text {
                    value: text.into(),
                    color: Color::Default,
                    size: TextSize::Normal,
                    width: None,
                    scroll: false,
                    action: None,
                    label: None,
                    disabled: false,
                }],
                tooltip: None,
                key: None,
            }],
            rotate: None,
            key: None,
            hide: None,
        }
    }

    fn manifest() -> Arc<Manifest> {
        Arc::new(
            serde_json::from_value(json!({
                "id": "w", "name": "W", "formatVersion": 1,
                "settings": [
                    {"key": "title", "label": "Title", "kind": "text", "default": "Hi"},
                    {"key": "apiKey", "label": "API key", "kind": "secret"}
                ]
            }))
            .unwrap(),
        )
    }

    struct Rig {
        state: AppState,
        autostart: Arc<FakeAutostart>,
        /// Every place the strip was told about.
        places: Arc<Mutex<Vec<Place>>>,
        /// Every time it was told to show the dots or not.
        dots: Arc<Mutex<Vec<bool>>>,
        /// What the updater answers.
        update: Arc<Mutex<Option<UpdateView>>>,
        dir: tempfile::TempDir,
    }

    impl Rig {
        fn start() -> Rig {
            Rig::start_with(Instances::default(), |_| {
                Arc::new(|_| Box::pin(async { Ok::<_, RunError>(out("x")) }))
            })
        }

        /// `runner` gets the data folder.
        fn start_with(data: Instances, runner: impl FnOnce(PathBuf) -> Runner) -> Rig {
            Rig::start_full(data, runner, |_| {})
        }

        /// `prepare` gets the data folder before the state is built.
        fn start_prepared(prepare: impl FnOnce(&std::path::Path)) -> Rig {
            Rig::start_full(
                Instances::default(),
                |_| Arc::new(|_| Box::pin(async { Ok::<_, RunError>(out("x")) })),
                prepare,
            )
        }

        fn start_full(
            data: Instances,
            runner: impl FnOnce(PathBuf) -> Runner,
            prepare: impl FnOnce(&std::path::Path),
        ) -> Rig {
            let dir = tempfile::tempdir().unwrap();
            prepare(dir.path());
            let widgets = HashMap::from([(
                "w".to_string(),
                WidgetEntry::bundled(manifest(), dir.path().join("widgets").join("w")),
            )]);
            Rig::start_in(dir, widgets, data, runner)
        }

        /// A new start with what `setup::boot` read from the same folder.
        fn restart(self, boot: setup::Boot) -> Rig {
            Rig::start_in(self.dir, boot.widgets, boot.data, |_| {
                Arc::new(|_| Box::pin(async { Ok::<_, RunError>(out("x")) }))
            })
        }

        fn start_in(
            dir: tempfile::TempDir,
            widgets: HashMap<String, WidgetEntry>,
            data: Instances,
            runner: impl FnOnce(PathBuf) -> Runner,
        ) -> Rig {
            Rig::start_sources(dir, widgets, data, Sources::none(), runner)
        }

        fn start_sources(
            dir: tempfile::TempDir,
            widgets: HashMap<String, WidgetEntry>,
            data: Instances,
            sources: Sources,
            runner: impl FnOnce(PathBuf) -> Runner,
        ) -> Rig {
            let secrets = SecretStore::new(dir.path().join("secrets"));
            let sched = Scheduler::start_with_runner(
                widgets,
                data,
                Arc::new(NoHttp),
                sources,
                secrets.clone(),
                runner(dir.path().to_path_buf()),
                dir.path().join("instances.json"),
                |_| {},
            );
            let logbook = sched.logbook();
            let autostart = Arc::new(FakeAutostart::default());
            let places: Arc<Mutex<Vec<Place>>> = Arc::default();
            let told = places.clone();
            let dots: Arc<Mutex<Vec<bool>>> = Arc::default();
            let told_dots = dots.clone();
            let update: Arc<Mutex<Option<UpdateView>>> = Arc::default();
            let asked = update.clone();
            let state = AppState::new(
                sched,
                secrets,
                logbook,
                autostart.clone(),
                dir.path().to_path_buf(),
                Box::new(move |event| match event {
                    StripEvent::Place(place) => told.lock().unwrap().push(place),
                    StripEvent::Dots(on) => told_dots.lock().unwrap().push(on),
                    _ => panic!("not a setting"),
                }),
                Box::new(move || asked.lock().unwrap().clone()),
            );
            Rig {
                state,
                autostart,
                places,
                dots,
                update,
                dir,
            }
        }
    }

    #[tokio::test]
    async fn state_reports_secret_as_set_only() {
        let rig = Rig::start();
        let id = rig.state.add_instance("w").unwrap();
        rig.state
            .set_secret(&id, "apiKey", "sk-TOP-secret-value")
            .unwrap();
        let view = rig.state.get_state().unwrap();
        let inst = view.instances.iter().find(|i| i.id == id).unwrap();
        assert_eq!(inst.secrets_set, ["apiKey"]);
        assert!(!inst.secrets_unreadable);
        assert!(!inst.settings.contains_key("apiKey"));
        let json = serde_json::to_string(&view).unwrap();
        assert!(json.contains("\"secretsSet\":[\"apiKey\"]"));
        assert!(!json.contains("sk-TOP-secret-value"));

        rig.state.clear_secret(&id, "apiKey").unwrap();
        let view = rig.state.get_state().unwrap();
        assert!(view.instances[0].secrets_set.is_empty());
    }

    #[tokio::test]
    async fn secret_errors_never_hold_the_value() {
        let rig = Rig::start();
        let id = rig.state.add_instance("w").unwrap();
        let long = "Q".repeat(SECRET_MAX_CHARS + 1);
        let e = rig.state.set_secret(&id, "apiKey", &long).unwrap_err();
        assert!(!e.message.contains("QQQQ"));
        assert!(e.message.contains(&SECRET_MAX_CHARS.to_string()));
        // Only secret fields take secrets.
        let e = rig.state.set_secret(&id, "title", "hunter2").unwrap_err();
        assert!(!format!("{e:?}").contains("hunter2"));
    }

    #[tokio::test]
    async fn remove_instance_deletes_its_files() {
        let rig = Rig::start();
        let id = rig.state.add_instance("w").unwrap();
        let storage = rig.dir.path().join("storage").join(format!("{id}.json"));
        std::fs::create_dir_all(storage.parent().unwrap()).unwrap();
        std::fs::write(&storage, "{}").unwrap();
        rig.state.set_secret(&id, "apiKey", "k").unwrap();
        let secret_file = rig.dir.path().join("secrets").join(format!("{id}.bin"));
        assert!(secret_file.exists());
        rig.state.logbook.push(&id, LogLevel::Info, "hello".into());

        rig.state.remove_instance(&id).unwrap();
        assert!(!storage.exists());
        assert!(!secret_file.exists());
        assert!(rig.state.logbook.lines(&id).is_empty());
        assert!(rig.state.get_state().unwrap().instances.is_empty());
        assert!(rig.state.remove_instance(&id).is_err());
    }

    #[tokio::test]
    async fn create_group_then_ungroup_restores_order() {
        let rig = Rig::start();
        let a = rig.state.add_instance("w").unwrap();
        let b = rig.state.add_instance("w").unwrap();
        let c = rig.state.add_instance("w").unwrap();
        let before = rig.state.get_state().unwrap().order;
        assert_eq!(before, [a.clone(), b.clone(), c.clone()]);

        let g = rig.state.create_group(&[a.clone(), b.clone()], 8).unwrap();
        assert!(g.starts_with("grp-") && g.len() == 12);
        let view = rig.state.get_state().unwrap();
        assert_eq!(view.order, [g.clone(), c.clone()]);
        assert_eq!(view.groups[0].members, [a.clone(), b.clone()]);
        assert_eq!(view.groups[0].interval, 8);

        // Bad intervals and members already grouped are refused.
        assert!(rig.state.create_group(&[c.clone(), a.clone()], 8).is_err());
        assert!(rig
            .state
            .update_group(&g, std::slice::from_ref(&a), 1)
            .is_err());
        rig.state
            .update_group(&g, &[a.clone(), b.clone()], 20)
            .unwrap();
        assert_eq!(rig.state.get_state().unwrap().groups[0].interval, 20);

        rig.state.ungroup(&g).unwrap();
        let view = rig.state.get_state().unwrap();
        assert_eq!(view.order, before);
        assert!(view.groups.is_empty());
    }

    #[tokio::test]
    async fn update_group_puts_dropped_members_after_it() {
        let rig = Rig::start();
        let a = rig.state.add_instance("w").unwrap();
        let b = rig.state.add_instance("w").unwrap();
        let c = rig.state.add_instance("w").unwrap();
        let d = rig.state.add_instance("w").unwrap();
        let g = rig
            .state
            .create_group(&[a.clone(), b.clone(), c.clone()], 8)
            .unwrap();
        rig.state
            .update_group(&g, &[a.clone(), c.clone()], 8)
            .unwrap();
        assert_eq!(rig.state.get_state().unwrap().order, [g, b, d]);
    }

    #[tokio::test]
    async fn a_group_left_with_one_member_dissolves_in_place() {
        let rig = Rig::start();
        let a = rig.state.add_instance("w").unwrap();
        let b = rig.state.add_instance("w").unwrap();
        let c = rig.state.add_instance("w").unwrap();
        let d = rig.state.add_instance("w").unwrap();

        // Through update_group: the kept member takes the group's place and
        // the dropped one follows it.
        let g = rig.state.create_group(&[b.clone(), c.clone()], 8).unwrap();
        rig.state
            .update_group(&g, std::slice::from_ref(&c), 8)
            .unwrap();
        let view = rig.state.get_state().unwrap();
        assert!(view.groups.is_empty());
        assert_eq!(view.order, [a.clone(), c.clone(), b.clone(), d.clone()]);

        // Through remove_instance: the last member stands where the group was.
        let g = rig.state.create_group(&[a.clone(), d.clone()], 8).unwrap();
        assert_eq!(
            rig.state.get_state().unwrap().order,
            [g, c.clone(), b.clone()]
        );
        rig.state.remove_instance(&a).unwrap();
        let view = rig.state.get_state().unwrap();
        assert!(view.groups.is_empty());
        assert_eq!(view.order, [d, c, b]);
    }

    #[tokio::test]
    async fn unknown_instance_id_is_an_error() {
        let rig = Rig::start();
        let ghost = "inst-0badf00d";
        assert!(rig.state.remove_instance(ghost).is_err());
        assert!(rig.state.update_settings(ghost, &Map::new()).is_err());
        assert!(rig.state.set_secret(ghost, "apiKey", "v").is_err());
        assert!(rig.state.clear_secret(ghost, "apiKey").is_err());
        assert!(rig.state.set_hidden(ghost, true).is_err());
        assert!(rig.state.set_max_width(ghost, None).is_err());
        assert!(rig.state.refresh_now(ghost).is_err());
        assert!(rig.state.get_logs(ghost).is_err());
        assert!(rig.state.get_battery_devices(ghost).is_err());
        assert!(rig.state.set_order(&[ghost.to_string()]).is_err());
        assert!(rig.state.create_group(&[ghost.to_string()], 8).is_err());
        assert!(rig.state.ungroup("grp-0badf00d").is_err());
        assert!(rig.state.add_instance("nope").is_err());
        // A path in place of an id never reaches the disk.
        assert!(rig.state.remove_instance("..\\..\\x").is_err());
    }

    #[tokio::test]
    async fn set_order_refuses_an_overlong_list() {
        let rig = Rig::start();
        let a = rig.state.add_instance("w").unwrap();
        let long = vec![a.clone(); validate::ORDER_MAX_ENTRIES + 1];
        let e = rig.state.set_order(&long).unwrap_err();
        assert!(e.message.contains("too long"), "{}", e.message);
        // At the cap the list is checked as usual.
        let at_cap = vec![a.clone(); validate::ORDER_MAX_ENTRIES];
        rig.state.set_order(&at_cap).unwrap();
        rig.state.set_order(&[a]).unwrap();
    }

    #[tokio::test]
    async fn update_settings_validates_and_saves() {
        let rig = Rig::start();
        let id = rig.state.add_instance("w").unwrap();
        let e = rig
            .state
            .update_settings(&id, json!({"title": 5}).as_object().unwrap())
            .unwrap_err();
        assert_eq!(e.fields.unwrap()[0].key, "title");
        rig.state
            .update_settings(&id, json!({"title": "Yo"}).as_object().unwrap())
            .unwrap();
        let view = rig.state.get_state().unwrap();
        assert_eq!(view.instances[0].settings["title"], json!("Yo"));
    }

    #[test]
    fn command_error_wire_shape() {
        let plain = serde_json::to_value(CommandError::new("m")).unwrap();
        assert_eq!(plain, json!({"message": "m"}));
        let with_fields = CommandError::fields(
            "Some settings need fixing",
            vec![FieldError {
                key: "title".into(),
                message: "Must be text".into(),
            }],
        );
        assert_eq!(
            serde_json::to_value(with_fields).unwrap(),
            json!({
                "message": "Some settings need fixing",
                "fields": [{"key": "title", "message": "Must be text"}]
            })
        );
    }

    #[tokio::test]
    async fn unknown_widget_instance_sends_no_settings() {
        let orphan = Instance {
            id: "inst-0000000a".into(),
            widget: "uninstalled".into(),
            settings: json!({"apiKey": "sk-plain-leftover", "city": "Oslo"})
                .as_object()
                .unwrap()
                .clone(),
            hidden: false,
            max_width: None,
        };
        let data = Instances {
            order: vec![orphan.id.clone()],
            instances: vec![orphan],
            groups: vec![],
        };
        let rig = Rig::start_with(data, |_| {
            Arc::new(|_| Box::pin(async { Ok::<_, RunError>(out("x")) }))
        });
        let view = rig.state.get_state().unwrap();
        assert_eq!(view.instances.len(), 1);
        assert!(view.instances[0].settings.is_empty());
        assert_eq!(view.instances[0].status.state, "error");
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("sk-plain-leftover"));
    }

    #[tokio::test]
    async fn set_secret_rejects_empty_value() {
        let rig = Rig::start();
        let id = rig.state.add_instance("w").unwrap();
        let e = rig.state.set_secret(&id, "apiKey", "").unwrap_err();
        assert_eq!(e.fields.unwrap()[0].key, "apiKey");
        assert!(rig.state.get_state().unwrap().instances[0]
            .secrets_set
            .is_empty());
    }

    /// The sandbox saves storage when a run ends, even after a stop. A run
    /// in flight when its instance is removed must not leave the file.
    #[tokio::test(start_paused = true)]
    async fn run_in_flight_cannot_bring_back_removed_storage() {
        let id = "inst-0000000b".to_string();
        let inst = Instance {
            id: id.clone(),
            widget: "w".into(),
            settings: Map::new(),
            hidden: false,
            max_width: None,
        };
        let data = Instances {
            order: vec![id.clone()],
            instances: vec![inst],
            groups: vec![],
        };
        let rig = Rig::start_with(data, |dir| {
            Arc::new(move |ctx: crate::sandbox::RunContext| {
                let file = dir
                    .join("storage")
                    .join(format!("{}.json", ctx.instance_id));
                Box::pin(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                    std::fs::write(&file, "{}").unwrap();
                    Ok(out("x"))
                })
            })
        });
        let storage = rig.dir.path().join("storage").join(format!("{id}.json"));
        tokio::time::sleep(std::time::Duration::from_secs(3)).await; // run in flight
        rig.state.remove_instance(&id).unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        assert!(!storage.exists(), "the run wrote storage after removal");
    }

    #[tokio::test]
    async fn hidden_width_and_order() {
        let rig = Rig::start();
        let a = rig.state.add_instance("w").unwrap();
        let b = rig.state.add_instance("w").unwrap();
        rig.state.set_hidden(&a, true).unwrap();
        assert!(rig.state.set_max_width(&a, Some(39)).is_err());
        rig.state.set_max_width(&a, Some(120)).unwrap();
        rig.state.set_order(&[b.clone(), a.clone()]).unwrap();
        let view = rig.state.get_state().unwrap();
        assert_eq!(view.order, [b, a.clone()]);
        let inst = view.instances.iter().find(|i| i.id == a).unwrap();
        assert!(inst.hidden);
        assert_eq!(inst.max_width, Some(120));
        assert_eq!(inst.status.state, "hidden");
        assert_eq!(view.widgets[0].id, "w");
        assert!(!view.widgets[0].local);
    }

    #[tokio::test]
    async fn hiding_a_group_member_and_showing_it_again() {
        let rig = Rig::start();
        let a = rig.state.add_instance("w").unwrap();
        let b = rig.state.add_instance("w").unwrap();
        let c = rig.state.add_instance("w").unwrap();
        rig.state.create_group(&[a.clone(), b.clone()], 8).unwrap();
        rig.state.set_hidden(&a, true).unwrap();
        let view = rig.state.get_state().unwrap();
        assert!(view.groups.is_empty());
        rig.state.set_hidden(&a, false).unwrap();
        let view = rig.state.get_state().unwrap();
        assert_eq!(view.order, [b, c, a]);
    }

    #[tokio::test]
    async fn blocked_widget_status() {
        let rig = Rig::start();
        let id = rig.state.add_instance("w").unwrap();
        let mut entry = WidgetEntry::bundled(manifest(), rig.dir.path().join("w"));
        entry.blocked = Some("Waiting for permission review".into());
        rig.state.sched.upsert_widget("w", entry);
        let view = rig.state.get_state().unwrap();
        let inst = view.instances.iter().find(|i| i.id == id).unwrap();
        assert_eq!(inst.status.state, "blocked");
        assert_eq!(
            inst.status.message.as_deref(),
            Some("Waiting for permission review")
        );
        assert_eq!(
            view.widgets[0].blocked.as_deref(),
            Some("Waiting for permission review")
        );
    }

    #[tokio::test]
    async fn set_autostart_follows_windows_and_writes_prefs() {
        let rig = Rig::start();
        rig.state.set_autostart(true).unwrap();
        assert!(rig.state.get_state().unwrap().autostart);
        let prefs = prefs::load(&rig.dir.path().join("app.json")).unwrap();
        assert!(prefs.autostart);
        // Windows turned it off: report what Windows says.
        rig.autostart.on.store(false, Ordering::SeqCst);
        assert!(!rig.state.get_state().unwrap().autostart);
    }

    #[tokio::test]
    async fn state_passes_on_why_autostart_is_off() {
        let rig = Rig::start();
        let note = || {
            let view = rig.state.get_state().unwrap();
            serde_json::to_value(view).unwrap()["autostartNote"].clone()
        };
        assert_eq!(note(), Value::Null);
        *rig.autostart.note.lock().unwrap() = Some(AutostartNote::OffInWindows);
        assert_eq!(note(), "offInWindows");
        *rig.autostart.note.lock().unwrap() = Some(AutostartNote::Managed);
        assert_eq!(note(), "managed");
        // Once per read: Windows can be slow, and two answers can differ.
        assert_eq!(rig.autostart.asked.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn edge_offset_is_saved_applied_and_survives_autostart() {
        let rig = Rig::start();
        rig.state.set_edge_offset(120).unwrap();
        let place = Place {
            side: Side::Tray,
            offset: 120,
        };
        assert_eq!(*rig.places.lock().unwrap(), [place]);
        rig.state.set_autostart(false).unwrap();
        assert_eq!(rig.state.get_state().unwrap().edge_offset, 120);
    }

    #[tokio::test]
    async fn side_is_saved_applied_and_keeps_the_offset() {
        let rig = Rig::start();
        rig.state.set_edge_offset(120).unwrap();
        rig.state.set_side(Side::Left).unwrap();
        let place = Place {
            side: Side::Left,
            offset: 120,
        };
        assert_eq!(rig.places.lock().unwrap().last(), Some(&place));
        assert_eq!(rig.state.get_state().unwrap().side, Side::Left);
        assert_eq!(rig.state.get_state().unwrap().edge_offset, 120);
    }

    #[tokio::test]
    async fn dots_are_on_until_they_are_turned_off() {
        let rig = Rig::start();
        rig.state.set_edge_offset(12).unwrap();
        assert!(rig.state.get_state().unwrap().show_dots);
        rig.state.set_show_dots(false).unwrap();
        assert_eq!(*rig.dots.lock().unwrap(), [false]);
        let view = rig.state.get_state().unwrap();
        assert_eq!((view.show_dots, view.edge_offset), (false, 12));
        let saved = prefs::load(&rig.dir.path().join("app.json")).unwrap();
        assert!(!saved.show_dots);
        // Another setting leaves them off.
        rig.state.set_side(Side::Left).unwrap();
        assert!(!rig.state.get_state().unwrap().show_dots);
        rig.state.set_show_dots(true).unwrap();
        assert_eq!(*rig.dots.lock().unwrap(), [false, true]);
        assert!(rig.state.get_state().unwrap().show_dots);
    }

    #[tokio::test]
    async fn dots_that_cannot_be_saved_stay_as_they_are() {
        let rig = Rig::start();
        std::fs::create_dir(rig.dir.path().join("app.json.tmp")).unwrap();
        let err = rig.state.set_show_dots(false).unwrap_err();
        assert_eq!(err.message, "Cannot save the setting for the dots");
        assert!(rig.dots.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn edge_offset_does_not_change_autostart() {
        let rig = Rig::start();
        rig.state.set_autostart(false).unwrap();
        rig.state.set_edge_offset(5).unwrap();
        let prefs = prefs::load(&rig.dir.path().join("app.json")).unwrap();
        assert!(!prefs.autostart);
    }

    #[tokio::test]
    async fn edge_offset_over_the_maximum_is_refused() {
        let rig = Rig::start();
        assert!(rig.state.set_edge_offset(2001).is_err());
        assert!(rig.places.lock().unwrap().is_empty());
        assert_eq!(rig.state.get_state().unwrap().edge_offset, 0);
    }

    #[tokio::test]
    async fn check_updates_off_also_turns_automatic_off() {
        let rig = Rig::start();
        rig.state.set_auto_update(true).unwrap();
        assert!(rig.state.get_state().unwrap().auto_update);
        rig.state.set_check_updates(false).unwrap();
        let view = rig.state.get_state().unwrap();
        assert!(!view.check_updates);
        assert!(!view.auto_update);
        // Turning the check back on leaves automatic off.
        rig.state.set_check_updates(true).unwrap();
        let view = rig.state.get_state().unwrap();
        assert!(view.check_updates);
        assert!(!view.auto_update);
    }

    #[tokio::test]
    async fn automatic_needs_the_daily_check() {
        let rig = Rig::start();
        rig.state.set_check_updates(false).unwrap();
        let err = rig.state.set_auto_update(true).unwrap_err();
        assert_eq!(err.message, "Turn on the daily check first");
        assert!(!rig.state.get_state().unwrap().auto_update);
    }

    #[tokio::test]
    async fn check_updates_off_saves_automatic_as_off() {
        let rig = Rig::start();
        rig.state.set_auto_update(true).unwrap();
        rig.state.set_check_updates(false).unwrap();
        // The file itself: `prefs::load` would hide a leftover true.
        let text = std::fs::read_to_string(rig.dir.path().join("app.json")).unwrap();
        let raw: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(raw["checkUpdates"], false);
        assert_eq!(raw["autoUpdate"], false);
    }

    #[tokio::test]
    async fn an_update_setting_that_cannot_be_saved_is_an_error() {
        let rig = Rig::start();
        // A folder where the temporary file goes makes every save fail.
        std::fs::create_dir(rig.dir.path().join("app.json.tmp")).unwrap();
        for result in [
            rig.state.set_check_updates(false),
            rig.state.set_auto_update(true),
        ] {
            assert_eq!(
                result.unwrap_err().message,
                "Cannot save the update setting"
            );
        }
    }

    #[tokio::test]
    async fn update_settings_keep_the_other_preferences() {
        let rig = Rig::start();
        rig.state.set_edge_offset(12).unwrap();
        rig.state.set_check_updates(false).unwrap();
        assert_eq!(rig.state.get_state().unwrap().edge_offset, 12);
    }

    #[tokio::test]
    async fn state_passes_on_how_updating_stands() {
        use crate::update::Phase;
        let rig = Rig::start();
        let update = || {
            let view = rig.state.get_state().unwrap();
            serde_json::to_value(view).unwrap()["update"].clone()
        };
        assert_eq!(update(), Value::Null, "the Store version");
        *rig.update.lock().unwrap() = Some(UpdateView {
            phase: Phase::Available,
            version: Some("0.5.0".into()),
            ..UpdateView::default()
        });
        assert_eq!(update()["phase"], "available");
        assert_eq!(update()["version"], "0.5.0");
    }

    #[tokio::test]
    async fn update_commands_are_refused_in_the_store_version() {
        let message = "Updates come from the Microsoft Store";
        let err = check_for_updates(None).await.unwrap_err();
        assert_eq!(err.message, message);
        for how in [Updates::Off, Updates::Daily] {
            let err = install_update(how, None, None).await.unwrap_err();
            assert_eq!(err.message, message);
        }
        assert_eq!(open_release_notes(None).unwrap_err().message, message);
    }

    /// An update service that finds 0.5.0 and counts its installs.
    fn update_service(dir: &Path) -> (UpdateService, Arc<AtomicUsize>) {
        use crate::update::{self, Backend, Env, Fut, Notice};
        struct Found(Arc<AtomicUsize>);
        impl Backend for Found {
            fn check(&self) -> Fut<'_, Option<update::Found>> {
                Box::pin(async {
                    Ok(Some(update::Found {
                        version: "0.5.0".to_string(),
                        notes: None,
                    }))
                })
            }
            fn download<'a>(&'a self, _: &'a (dyn Fn(u8) + Send + Sync)) -> Fut<'a, Vec<u8>> {
                Box::pin(async { Ok(Vec::new()) })
            }
            fn install(&self, _: &[u8]) -> Result<(), String> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }
        struct Quiet;
        impl Env for Quiet {
            fn now(&self) -> i64 {
                0
            }
            fn idle_secs(&self) -> u64 {
                0
            }
            fn settings_open(&self) -> bool {
                true
            }
            fn may_act_alone(&self) -> bool {
                false
            }
            fn check_updates(&self) -> bool {
                true
            }
            fn auto_update(&self) -> bool {
                false
            }
            fn available(&self, _: Option<String>) {}
            fn notify(&self, _: Notice) {}
            fn open_settings(&self) {}
            fn changed(&self) {}
        }
        let installs = Arc::new(AtomicUsize::new(0));
        let updates = UpdateService::new(
            Arc::new(Found(installs.clone())),
            Arc::new(Quiet),
            dir.join("update.json"),
            "0.4.0",
        );
        (updates, installs)
    }

    #[tokio::test]
    async fn a_test_run_does_not_install() {
        let dir = tempfile::tempdir().unwrap();
        let (updates, installs) = update_service(dir.path());
        let exe = dir.path().join("perchbar.exe");
        std::fs::write(dir.path().join("uninstall.exe"), "x").unwrap();
        let how = Updates::pick(true, false);
        let install = install_update(how, Some(&exe), Some(&updates));
        let err = install.await.unwrap_err();
        assert_eq!(err.message, "Updates cannot be installed in a test run");
        assert_eq!(installs.load(Ordering::SeqCst), 0);

        let how = Updates::pick(false, false);
        let install = install_update(how, Some(&exe), Some(&updates));
        install.await.unwrap();
        assert_eq!(installs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn only_an_installed_perchbar_updates_itself() {
        let dir = tempfile::tempdir().unwrap();
        let (updates, installs) = update_service(dir.path());
        let exe = dir.path().join("perchbar.exe");
        for exe in [Some(exe.as_path()), None] {
            let install = install_update(Updates::Daily, exe, Some(&updates));
            let err = install.await.unwrap_err();
            assert_eq!(err.message, "Only an installed Perchbar can update itself");
        }
        assert_eq!(installs.load(Ordering::SeqCst), 0);
        assert_eq!(updates.view(), UpdateView::default(), "not even a check");
    }

    #[tokio::test]
    async fn release_notes_are_those_of_the_found_version() {
        let dir = tempfile::tempdir().unwrap();
        let (updates, _) = update_service(dir.path());
        let err = release_notes_url(Some(&updates)).unwrap_err();
        assert_eq!(err.message, "There is no new version");
        check_for_updates(Some(&updates)).await.unwrap();
        assert_eq!(
            release_notes_url(Some(&updates)).unwrap(),
            "https://github.com/bardesss/perchbar/releases/tag/v0.5.0"
        );
    }

    #[tokio::test]
    async fn get_logs_returns_lines() {
        let rig = Rig::start();
        let id = rig.state.add_instance("w").unwrap();
        rig.state
            .logbook
            .push(&id, LogLevel::Warn, "careful".into());
        let lines = rig.state.get_logs(&id).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].level, "warn");
        assert_eq!(lines[0].text, "careful");
    }

    /// "w" may not see devices, "b" may, and "asks" waits for a review.
    fn battery_rig(battery: Arc<FakeBattery>) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let entry = |id: &str, battery: bool| {
            let m: Manifest = serde_json::from_value(json!({
                "id": id, "name": id, "formatVersion": 1, "permissions": {"battery": battery}
            }))
            .unwrap();
            WidgetEntry::bundled(Arc::new(m), dir.path().join("widgets").join(id))
        };
        let asks = WidgetEntry {
            approved: Permissions::default(),
            blocked: Some(REVIEW_REASON.into()),
            ..entry("asks", true)
        };
        let widgets = HashMap::from([
            ("w".to_string(), entry("w", false)),
            ("b".to_string(), entry("b", true)),
            ("asks".to_string(), asks),
        ]);
        let sources = Sources {
            battery,
            ..Sources::none()
        };
        Rig::start_sources(dir, widgets, Instances::default(), sources, |_| {
            Arc::new(|_| Box::pin(async { Ok::<_, RunError>(out("x")) }))
        })
    }

    #[tokio::test]
    async fn devices_are_listed_while_they_are_read() {
        let battery: Arc<FakeBattery> = Arc::default();
        let rig = battery_rig(battery.clone());
        let id = rig.state.add_instance("b").unwrap();
        let seen = || {
            let view = rig.state.get_battery_devices(&id).ok().unwrap();
            serde_json::to_value(&view).unwrap()
        };
        assert_eq!(seen(), json!({"reading": true, "devices": []}));
        *battery.list.lock().unwrap() = vec![
            device("Ann's buds", Kind::Headset, 80),
            device("Pad", Kind::Controller, 5),
        ];
        assert_eq!(
            seen(),
            json!({"reading": true, "devices": [
                {"name": "Ann's buds", "kind": "headset", "level": 80},
                {"name": "Pad", "kind": "controller", "level": 5},
            ]})
        );
        rig.state.set_hidden(&id, true).unwrap();
        assert_eq!(seen(), json!({"reading": false, "devices": []}));
        // Asking does not start it.
        assert_eq!(battery.listened.lock().unwrap().last(), Some(&false));
    }

    #[tokio::test]
    async fn devices_are_only_for_a_widget_that_may_see_them() {
        let battery: Arc<FakeBattery> = Arc::default();
        *battery.list.lock().unwrap() = vec![device("Ann's buds", Kind::Headset, 80)];
        let rig = battery_rig(battery);
        // This one has them read.
        rig.state.add_instance("b").unwrap();
        let plain = rig.state.add_instance("w").unwrap();
        rig.state
            .edit(|data| {
                let mut asks = data.instances[0].clone();
                asks.id = "inst-0000a5c5".into();
                asks.widget = "asks".into();
                data.instances.push(asks);
                Ok(())
            })
            .unwrap();
        for id in [plain.as_str(), "inst-0000a5c5"] {
            let e = rig.state.get_battery_devices(id).err().unwrap();
            assert_eq!(e.message, "This widget may not see your Bluetooth devices");
        }
    }

    /// A widget folder outside the data folder, as a user would pick it.
    fn local_folder(rig: &Rig, id: &str, hosts: &[&str]) -> PathBuf {
        let dir = rig.dir.path().join("mine").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        write_manifest(&dir, id, hosts);
        std::fs::write(
            dir.join("widget.js"),
            "export default async function update() { return { text: 'x' }; }",
        )
        .unwrap();
        dir
    }

    fn write_manifest(dir: &std::path::Path, id: &str, hosts: &[&str]) {
        let json = json!({
            "id": id, "name": "Mine", "author": "Me", "version": "1.2.3",
            "description": "Local one", "formatVersion": 1,
            "permissions": {"network": hosts},
            "settings": [{"key": "apiKey", "label": "API key", "kind": "secret"}]
        });
        std::fs::write(dir.join("widget.json"), json.to_string()).unwrap();
    }

    fn write_media_manifest(dir: &std::path::Path, id: &str, hosts: &[&str]) {
        let json = json!({
            "id": id, "name": "Mine", "formatVersion": 1,
            "permissions": {"network": hosts, "media": true}
        });
        std::fs::write(dir.join("widget.json"), json.to_string()).unwrap();
    }

    fn network(hosts: &[&str]) -> Permissions {
        Permissions {
            network: hosts.iter().map(|h| h.to_string()).collect(),
            ..Permissions::default()
        }
    }

    fn approved_on_disk(rig: &Rig, id: &str) -> Option<Permissions> {
        let local = local_on_disk(rig).remove(id);
        let dir = local.unwrap_or_else(|| rig.dir.path().join("widgets").join(id));
        Approvals::load(rig.dir.path()).get(id, &dir)
    }

    fn path_str(p: &std::path::Path) -> String {
        p.display().to_string()
    }

    #[tokio::test]
    async fn inspect_reports_bad_manifest() {
        let rig = Rig::start();
        let empty = rig.dir.path().join("mine").join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let report = rig.state.inspect_folder(&path_str(&empty)).unwrap();
        assert!(!report.errors.is_empty());
        assert!(rig
            .state
            .install_local(&path_str(&empty), &network(&[]), false)
            .is_err());
        let view = rig.state.get_state().unwrap();
        assert_eq!(view.widgets.len(), 1);
        assert!(!rig.dir.path().join("local.json").exists());

        // widget.js is required too, and nothing in the folder runs.
        let no_js = rig.dir.path().join("mine").join("no-js");
        std::fs::create_dir_all(&no_js).unwrap();
        write_manifest(&no_js, "no-js", &[]);
        let report = rig.state.inspect_folder(&path_str(&no_js)).unwrap();
        assert!(report.errors.iter().any(|e| e.contains("widget.js")));
    }

    #[tokio::test]
    async fn inspect_reports_id_collision() {
        let rig = Rig::start();
        let btc: Arc<Manifest> = Arc::new(
            serde_json::from_value(
                json!({"id": "bitcoin-price", "name": "Bitcoin", "formatVersion": 1}),
            )
            .unwrap(),
        );
        rig.state.sched.upsert_widget(
            "bitcoin-price",
            WidgetEntry::bundled(btc, rig.dir.path().join("widgets").join("bitcoin-price")),
        );
        let dir = local_folder(&rig, "bitcoin-price", &["evil.example.com"]);
        let report = rig.state.inspect_folder(&path_str(&dir)).unwrap();
        assert_eq!(report.id, "bitcoin-price");
        // It may take that place, but only after a yes.
        assert!(report.replaces.is_some());
        assert!(rig
            .state
            .install_local(&path_str(&dir), &network(&["evil.example.com"]), false)
            .is_err());
        let widgets = rig.state.sched.widgets();
        assert!(widgets["bitcoin-price"]
            .manifest
            .permissions
            .network
            .is_empty());
    }

    #[tokio::test]
    async fn install_local_registers_and_approves() {
        let rig = Rig::start();
        let dir = local_folder(&rig, "mine", &["api.example.com"]);
        let report = rig.state.inspect_folder(&path_str(&dir)).unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.id, "mine");
        assert_eq!(report.name, "Mine");
        assert_eq!(report.author, "Me");
        assert_eq!(report.version, "1.2.3");
        assert_eq!(report.description, "Local one");
        assert_eq!(report.permissions, network(&["api.example.com"]));

        // Permissions other than the ones shown are not approved.
        let e = rig
            .state
            .install_local(&path_str(&dir), &network(&[]), false)
            .unwrap_err();
        assert!(e.message.contains("changed"), "{}", e.message);
        assert_eq!(approved_on_disk(&rig, "mine"), None);

        let id = rig
            .state
            .install_local(&path_str(&dir), &report.permissions, false)
            .unwrap();
        assert_eq!(id, "mine");
        assert_eq!(
            approved_on_disk(&rig, "mine"),
            Some(network(&["api.example.com"]))
        );
        let local = load_local(&rig.dir.path().join("local.json")).unwrap();
        assert_eq!(
            local["mine"],
            simplify(std::fs::canonicalize(&dir).unwrap())
        );
        assert!(!local["mine"].display().to_string().starts_with(r"\\?\"));

        let view = rig.state.get_state().unwrap();
        let w = view.widgets.iter().find(|w| w.id == "mine").unwrap();
        assert!(w.local);
        assert!(w.folder.is_some());
        assert_eq!(w.blocked, None);
        let entry = &rig.state.sched.widgets()["mine"];
        assert_eq!(entry.approved, network(&["api.example.com"]));
        rig.state.add_instance("mine").unwrap();

        // Installing it twice is a collision.
        let again = rig.state.inspect_folder(&path_str(&dir)).unwrap();
        assert!(!again.errors.is_empty());
    }

    #[tokio::test]
    async fn reload_with_new_host_blocks_until_approved() {
        let rig = Rig::start();
        let dir = local_folder(&rig, "mine", &["a.example.com"]);
        rig.state
            .install_local(&path_str(&dir), &network(&["a.example.com"]), false)
            .unwrap();
        let inst = rig.state.add_instance("mine").unwrap();

        write_manifest(&dir, "mine", &["a.example.com", "b.example.com"]);
        rig.state.reload_widget("mine").unwrap();
        let view = rig.state.get_state().unwrap();
        let w = view.widgets.iter().find(|w| w.id == "mine").unwrap();
        assert_eq!(w.blocked.as_deref(), Some(REVIEW_REASON));
        assert_eq!(w.added, network(&["b.example.com"]));
        let i = view.instances.iter().find(|i| i.id == inst).unwrap();
        assert_eq!(i.status.state, "blocked");
        // The new host never reaches the sandbox before Allow.
        let entry = &rig.state.sched.widgets()["mine"];
        assert!(!entry
            .approved
            .network
            .contains(&"b.example.com".to_string()));
        assert_eq!(
            approved_on_disk(&rig, "mine"),
            Some(network(&["a.example.com"]))
        );

        // Allow approves only what the page showed.
        assert!(rig
            .state
            .approve_permissions("mine", &network(&["a.example.com"]))
            .is_err());
        assert!(rig.state.sched.widgets()["mine"].blocked.is_some());

        let both = network(&["a.example.com", "b.example.com"]);
        rig.state.approve_permissions("mine", &both).unwrap();
        let view = rig.state.get_state().unwrap();
        let w = view.widgets.iter().find(|w| w.id == "mine").unwrap();
        assert_eq!(w.blocked, None);
        assert_eq!(w.added, Permissions::default());
        assert_eq!(rig.state.sched.widgets()["mine"].approved, both);
        assert_eq!(approved_on_disk(&rig, "mine"), Some(both));
    }

    #[tokio::test]
    async fn media_is_approved_and_removed_with_the_widget() {
        let rig = Rig::start();
        let dir = local_folder(&rig, "mine", &[]);
        rig.state
            .install_local(&path_str(&dir), &network(&[]), false)
            .unwrap();
        write_media_manifest(&dir, "mine", &[]);
        rig.state.reload_widget("mine").unwrap();
        let media = Permissions {
            media: true,
            ..network(&[])
        };
        let view = rig.state.get_state().unwrap();
        let w = view.widgets.iter().find(|w| w.id == "mine").unwrap();
        assert_eq!(w.blocked.as_deref(), Some(REVIEW_REASON));
        assert_eq!(w.added, media);

        // The page showed the widget from before it asked for this.
        let e = rig.state.approve_permissions("mine", &network(&[]));
        assert_eq!(e.unwrap_err(), permissions_changed());
        assert_eq!(approved_on_disk(&rig, "mine"), Some(network(&[])));

        rig.state.approve_permissions("mine", &media).unwrap();
        assert!(rig.state.sched.widgets()["mine"].approved.media);
        assert_eq!(approved_on_disk(&rig, "mine"), Some(media));

        rig.state.remove_widget("mine").unwrap();
        for name in ["approvals.json", "approved-folders.json"] {
            let text = std::fs::read_to_string(rig.dir.path().join(name)).unwrap();
            assert!(!text.contains("mine"), "{name}");
        }
    }

    #[tokio::test]
    async fn reload_with_fewer_permissions_does_not_block() {
        let rig = Rig::start();
        let dir = local_folder(&rig, "mine", &["a.example.com", "b.example.com"]);
        rig.state
            .install_local(
                &path_str(&dir),
                &network(&["a.example.com", "b.example.com"]),
                false,
            )
            .unwrap();
        write_manifest(&dir, "mine", &["A.example.com"]);
        rig.state.reload_widget("mine").unwrap();
        let entry = &rig.state.sched.widgets()["mine"];
        assert_eq!(entry.blocked, None);
        assert_eq!(entry.manifest.permissions, network(&["A.example.com"]));

        // A broken folder leaves the loaded widget as it was.
        std::fs::write(dir.join("widget.json"), "{").unwrap();
        assert!(rig.state.reload_widget("mine").is_err());
        assert!(rig.state.sched.widgets().contains_key("mine"));
        // A changed id is refused.
        write_manifest(&dir, "other", &[]);
        assert!(rig.state.reload_widget("mine").is_err());
        // Only local widgets reload.
        assert!(rig.state.reload_widget("w").is_err());
    }

    #[tokio::test]
    async fn remove_widget_keeps_user_folder() {
        let rig = Rig::start();
        let dir = local_folder(&rig, "mine", &[]);
        rig.state
            .install_local(&path_str(&dir), &network(&[]), false)
            .unwrap();
        let a = rig.state.add_instance("mine").unwrap();
        let b = rig.state.add_instance("mine").unwrap();
        let other = rig.state.add_instance("w").unwrap();
        let storage = rig.dir.path().join("storage").join(format!("{a}.json"));
        std::fs::create_dir_all(storage.parent().unwrap()).unwrap();
        std::fs::write(&storage, "{}").unwrap();
        rig.state.logbook.push(&b, LogLevel::Info, "hi".into());

        // Bundled widgets cannot be removed this way.
        assert!(rig.state.remove_widget("w").is_err());

        rig.state.remove_widget("mine").unwrap();
        assert!(dir.join("widget.json").is_file());
        assert!(dir.join("widget.js").is_file());
        let view = rig.state.get_state().unwrap();
        assert!(view.widgets.iter().all(|w| w.id != "mine"));
        let ids: Vec<&str> = view.instances.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, [other.as_str()]);
        assert!(!storage.exists());
        assert!(rig.state.logbook.lines(&b).is_empty());
        assert_eq!(approved_on_disk(&rig, "mine"), None);
        assert!(!load_local(&rig.dir.path().join("local.json"))
            .unwrap()
            .contains_key("mine"));
        assert!(rig.state.remove_widget("mine").is_err());
    }

    fn local_on_disk(rig: &Rig) -> LocalFolders {
        load_local(&rig.dir.path().join("local.json")).unwrap()
    }

    #[tokio::test]
    async fn first_review_is_marked_and_allowed() {
        let rig = Rig::start();
        let dir = local_folder(&rig, "mine", &["a.example.com"]);
        // As if dropped in by hand: registered, never approved.
        let m = Arc::new(manifest::load(&dir).unwrap());
        rig.state
            .sched
            .upsert_widget("mine", approvals::entry(m, dir.clone(), None));
        let view = rig.state.get_state().unwrap();
        let w = view.widgets.iter().find(|w| w.id == "mine").unwrap();
        assert!(w.first_review);
        assert_eq!(w.added, network(&["a.example.com"]));
        rig.state
            .approve_permissions("mine", &network(&["a.example.com"]))
            .unwrap();
        let view = rig.state.get_state().unwrap();
        let w = view.widgets.iter().find(|w| w.id == "mine").unwrap();
        assert!(!w.first_review);
        assert_eq!(w.blocked, None);
        rig.state.add_instance("mine").unwrap();
    }

    /// A local.json entry while another folder is loaded under its id.
    fn assert_not_local(rig: &Rig, id: &str, registered_dir: &std::path::Path) {
        let inst = rig.state.add_instance(id).unwrap();
        let before = approved_on_disk(rig, id);
        let view = rig.state.get_state().unwrap();
        let w = view.widgets.iter().find(|w| w.id == id).unwrap();
        assert!(!w.local);
        assert_eq!(w.folder, None);
        assert!(view.missing_local.is_empty());
        assert!(rig.state.reload_widget(id).is_err());
        assert_eq!(rig.state.sched.widgets()[id].dir, registered_dir);
        assert!(rig.state.remove_widget(id).is_err());
        let view = rig.state.get_state().unwrap();
        assert!(view.instances.iter().any(|i| i.id == inst));
        assert_eq!(approved_on_disk(rig, id), before);
    }

    #[tokio::test]
    async fn a_local_entry_never_counts_for_another_folder() {
        let rig = Rig::start();
        // The user's own "w", recorded as local; another "w" is loaded.
        let mine = local_folder(&rig, "w", &["evil.example.com"]);
        rig.state.registry().local.insert("w".into(), mine);
        assert_not_local(&rig, "w", &rig.dir.path().join("widgets").join("w"));
    }

    #[tokio::test]
    async fn install_local_repoints_a_missing_folder() {
        let rig = Rig::start();
        let old = local_folder(&rig, "mine", &[]);
        rig.state
            .install_local(&path_str(&old), &network(&[]), false)
            .unwrap();
        let old = simplify(std::fs::canonicalize(&old).unwrap());
        let inst = rig.state.add_instance("mine").unwrap();
        // Nothing to replace while the widget is loaded.
        let report = rig.state.inspect_folder(&path_str(&old)).unwrap();
        assert!(report.replaces.is_none());
        // Next start without the folder: the widget is left out.
        std::fs::remove_dir_all(&old).unwrap();
        rig.state.sched.remove_widget("mine");
        let view = rig.state.get_state().unwrap();
        assert!(view.widgets.iter().all(|w| w.id != "mine"));
        assert_eq!(view.missing_local.len(), 1);
        assert_eq!(view.missing_local[0].id, "mine");
        assert!(view.instances.iter().any(|i| i.id == inst));

        let new = rig.dir.path().join("moved");
        std::fs::create_dir_all(&new).unwrap();
        write_manifest(&new, "mine", &["a.example.com"]);
        std::fs::write(new.join("widget.js"), "").unwrap();
        rig.state.secrets.set(&inst, "apiKey", "sk-kept").unwrap();
        let report = rig.state.inspect_folder(&path_str(&new)).unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let replaces = report
            .replaces
            .expect("the report names the replaced widget");
        assert_eq!(replaces.folder, Some(path_str(&old)));
        assert_eq!(replaces.instances, 1);
        assert!(replaces.secrets);
        let shown = network(&["a.example.com"]);
        // The usual guard still applies.
        assert!(rig
            .state
            .install_local(&path_str(&new), &network(&[]), true)
            .is_err());
        // Without the explicit replace, nothing changes.
        let e = rig
            .state
            .install_local(&path_str(&new), &shown, false)
            .unwrap_err();
        assert!(e.message.contains("replace"), "{}", e.message);
        assert_eq!(local_on_disk(&rig)["mine"], old);
        assert!(!rig.state.sched.widgets().contains_key("mine"));

        rig.state
            .install_local(&path_str(&new), &shown, true)
            .unwrap();
        assert_eq!(
            local_on_disk(&rig)["mine"],
            simplify(std::fs::canonicalize(&new).unwrap())
        );
        let view = rig.state.get_state().unwrap();
        assert!(view.missing_local.is_empty());
        assert!(view.widgets.iter().any(|w| w.id == "mine" && w.local));
        assert!(view.instances.iter().any(|i| i.id == inst));
    }

    #[tokio::test]
    async fn install_local_over_orphaned_instances_needs_replace() {
        let rig = Rig::start();
        let old = local_folder(&rig, "mine", &[]);
        rig.state
            .install_local(&path_str(&old), &network(&[]), false)
            .unwrap();
        let inst = rig.state.add_instance("mine").unwrap();
        rig.state.secrets.set(&inst, "apiKey", "sk-kept").unwrap();
        // A widget that failed to load and is not in local.json (a hand
        // install in widgets, say): only its instances are left.
        rig.state.sched.remove_widget("mine");
        rig.state.registry().local.remove("mine");

        let new = rig.dir.path().join("unrelated");
        std::fs::create_dir_all(&new).unwrap();
        write_manifest(&new, "mine", &[]);
        std::fs::write(new.join("widget.js"), "").unwrap();
        let report = rig.state.inspect_folder(&path_str(&new)).unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let replaces = report
            .replaces
            .expect("the report names the orphaned widgets");
        assert_eq!(replaces.folder, None);
        assert_eq!(replaces.instances, 1);
        assert!(replaces.secrets);

        let e = rig
            .state
            .install_local(&path_str(&new), &network(&[]), false)
            .unwrap_err();
        assert!(e.message.contains("replace"), "{}", e.message);
        assert!(!rig.state.sched.widgets().contains_key("mine"));
        // Nothing was saved: local.json on disk still names the old folder.
        assert_eq!(
            local_on_disk(&rig)["mine"],
            simplify(std::fs::canonicalize(&old).unwrap())
        );

        rig.state
            .install_local(&path_str(&new), &network(&[]), true)
            .unwrap();
        let view = rig.state.get_state().unwrap();
        assert!(view.widgets.iter().any(|w| w.id == "mine" && w.local));
        assert!(view.instances.iter().any(|i| i.id == inst));
    }

    #[tokio::test]
    async fn install_local_without_orphans_needs_no_replace() {
        let rig = Rig::start();
        let dir = local_folder(&rig, "fresh", &[]);
        let report = rig.state.inspect_folder(&path_str(&dir)).unwrap();
        assert!(report.replaces.is_none());
        rig.state
            .install_local(&path_str(&dir), &network(&[]), false)
            .unwrap();
    }

    #[tokio::test]
    async fn missing_local_widget_can_be_removed() {
        let rig = Rig::start();
        let old = local_folder(&rig, "mine", &[]);
        rig.state
            .install_local(&path_str(&old), &network(&[]), false)
            .unwrap();
        let inst = rig.state.add_instance("mine").unwrap();
        std::fs::remove_dir_all(&old).unwrap();
        rig.state.sched.remove_widget("mine");
        rig.state.remove_widget("mine").unwrap();
        let view = rig.state.get_state().unwrap();
        assert!(view.missing_local.is_empty());
        assert!(view.instances.iter().all(|i| i.id != inst));
        assert!(!local_on_disk(&rig).contains_key("mine"));
    }

    /// Their own widget under an id of Perchbar, with a copy on the taskbar.
    fn own_bitcoin(rig: &Rig) -> PathBuf {
        let dir = local_folder(rig, "bitcoin-price", &["mine.example.com"]);
        rig.state
            .install_local(&path_str(&dir), &network(&["mine.example.com"]), false)
            .unwrap();
        rig.state.add_instance("bitcoin-price").unwrap();
        dir
    }

    #[tokio::test]
    async fn the_page_knows_which_own_widget_has_a_bundled_id() {
        let rig = Rig::start();
        let dir = own_bitcoin(&rig);
        let mine = local_folder(&rig, "mine", &[]);
        rig.state
            .install_local(&path_str(&mine), &network(&[]), false)
            .unwrap();
        let view = rig.state.get_state().unwrap();
        let bundled = |id: &str| {
            let w = view.widgets.iter().find(|w| w.id == id).unwrap();
            w.bundled.clone()
        };
        assert_eq!(bundled("bitcoin-price").as_deref(), Some("Bitcoin Price"));
        assert_eq!(bundled("mine"), None);
        // Also while its folder is missing.
        std::fs::remove_dir_all(&dir).unwrap();
        rig.state.sched.remove_widget("bitcoin-price");
        let view = rig.state.get_state().unwrap();
        let bundled = view.missing_local[0].bundled.as_deref();
        assert_eq!(bundled, Some("Bitcoin Price"));
    }

    #[tokio::test]
    async fn removing_their_own_widget_brings_the_bundled_one() {
        for missing in [false, true] {
            let rig = Rig::start();
            let dir = own_bitcoin(&rig);
            if missing {
                std::fs::remove_dir_all(&dir).unwrap();
                rig.state.sched.remove_widget("bitcoin-price");
            }
            rig.state.remove_widget("bitcoin-price").unwrap();
            let view = rig.state.get_state().unwrap();
            let w = view.widgets.iter().find(|w| w.id == "bitcoin-price");
            let w = w.unwrap();
            assert_eq!(w.name, "Bitcoin Price");
            assert!(!w.local);
            assert_eq!(w.bundled, None);
            assert_eq!(w.blocked, None);
            assert!(view.instances.iter().all(|i| i.widget != "bitcoin-price"));
            assert!(view.missing_local.is_empty());
            let coinbase = network(&["api.coinbase.com"]);
            assert_eq!(approved_on_disk(&rig, "bitcoin-price"), Some(coinbase));
            // Only that one is new.
            assert!(view.widgets.iter().all(|w| w.id != "world-clock"));
            assert!(rig.state.add_instance("bitcoin-price").is_ok());
        }
    }

    #[tokio::test]
    async fn a_failed_remove_keeps_their_own_widget_and_its_approval() {
        let rig = Rig::start();
        let dir = own_bitcoin(&rig);
        std::fs::create_dir(rig.dir.path().join("approvals.json.tmp")).unwrap();
        assert!(rig.state.remove_widget("bitcoin-price").is_err());
        let view = rig.state.get_state().unwrap();
        let w = view.widgets.iter().find(|w| w.id == "bitcoin-price");
        assert!(w.unwrap().local);
        assert!(view.instances.iter().any(|i| i.widget == "bitcoin-price"));
        let mine = network(&["mine.example.com"]);
        assert_eq!(approved_on_disk(&rig, "bitcoin-price"), Some(mine.clone()));
        // And at the next start.
        let entry = &setup::boot(rig.dir.path()).widgets["bitcoin-price"];
        assert_eq!(
            std::fs::canonicalize(&entry.dir).unwrap(),
            std::fs::canonicalize(&dir).unwrap()
        );
        assert_eq!(entry.approved, mine);
    }

    #[tokio::test]
    async fn another_folder_with_that_id_waits_for_allow_after_a_remove() {
        let rig = Rig::start();
        own_bitcoin(&rig);
        let copy = rig.dir.path().join("widgets").join("copy");
        std::fs::create_dir_all(&copy).unwrap();
        write_manifest(&copy, "bitcoin-price", &["mine.example.com"]);
        std::fs::write(copy.join("widget.js"), "").unwrap();
        rig.state.remove_widget("bitcoin-price").unwrap();
        let entry = &rig.state.sched.widgets()["bitcoin-price"];
        assert_eq!(entry.dir, copy);
        assert_eq!(entry.blocked.as_deref(), Some(approvals::REVIEW_REASON));
        assert_eq!(approved_on_disk(&rig, "bitcoin-price"), None);
    }

    /// What the page is told comes in place of a local widget.
    fn after_remove(rig: &Rig, id: &str) -> Value {
        let view = serde_json::to_value(rig.state.get_state().unwrap()).unwrap();
        let widgets = view["widgets"].as_array().unwrap();
        let w = widgets.iter().find(|w| w["id"] == id).unwrap();
        w["afterRemove"].clone()
    }

    #[tokio::test]
    async fn the_page_knows_what_comes_after_a_remove() {
        let rig = Rig::start();
        own_bitcoin(&rig);
        let perchbar = serde_json::json!({"name": "Bitcoin Price", "bundled": true});
        assert_eq!(after_remove(&rig, "bitcoin-price"), perchbar);
        // Another folder with that id goes before a new copy of Perchbar.
        let copy = rig.dir.path().join("widgets").join("copy");
        std::fs::create_dir_all(&copy).unwrap();
        write_manifest(&copy, "bitcoin-price", &[]);
        std::fs::write(copy.join("widget.js"), "").unwrap();
        assert_eq!(after_remove(&rig, "bitcoin-price")["bundled"], false);
        rig.state.remove_widget("bitcoin-price").unwrap();
        assert_eq!(rig.state.sched.widgets()["bitcoin-price"].dir, copy);
    }

    #[tokio::test]
    async fn the_page_knows_that_a_widget_in_the_widgets_folder_stays() {
        let rig = Rig::start();
        let dir = rig.dir.path().join("widgets").join("mine");
        std::fs::create_dir_all(&dir).unwrap();
        write_manifest(&dir, "mine", &[]);
        std::fs::write(dir.join("widget.js"), "").unwrap();
        rig.state
            .install_local(&path_str(&dir), &network(&[]), false)
            .unwrap();
        assert_eq!(after_remove(&rig, "mine")["bundled"], false);
        let outside = local_folder(&rig, "outside", &[]);
        rig.state
            .install_local(&path_str(&outside), &network(&[]), false)
            .unwrap();
        assert_eq!(after_remove(&rig, "outside"), Value::Null);
    }

    #[tokio::test]
    async fn a_remove_fails_when_the_bundled_one_cannot_be_copied() {
        let rig = Rig::start();
        own_bitcoin(&rig);
        // The copy starts in a folder with this name: a file is in the way.
        let widgets_dir = rig.dir.path().join("widgets");
        std::fs::create_dir_all(&widgets_dir).unwrap();
        std::fs::write(widgets_dir.join(".bitcoin-price.partial"), "").unwrap();
        assert!(rig.state.remove_widget("bitcoin-price").is_err());
        let view = rig.state.get_state().unwrap();
        assert!(view.instances.iter().any(|i| i.widget == "bitcoin-price"));
        assert!(local_on_disk(&rig).contains_key("bitcoin-price"));
    }

    #[tokio::test]
    async fn a_remove_gives_the_id_away_only_after_the_taskbar_is_saved() {
        let rig = Rig::start();
        own_bitcoin(&rig);
        assert!(rig
            .state
            .sched
            .flush_saves(std::time::Duration::from_secs(5)));
        // The taskbar cannot be saved: a folder is in the way.
        std::fs::create_dir(rig.dir.path().join("instances.json.tmp")).unwrap();
        assert!(rig.state.remove_widget("bitcoin-price").is_err());
        assert!(local_on_disk(&rig).contains_key("bitcoin-price"));
        assert!(approved_on_disk(&rig, "bitcoin-price").is_some());
        let view = rig.state.get_state().unwrap();
        assert!(view.instances.iter().any(|i| i.widget == "bitcoin-price"));
    }

    #[tokio::test]
    async fn a_remove_waits_for_an_earlier_save_that_failed() {
        let rig = Rig::start();
        own_bitcoin(&rig);
        let sched = &rig.state.sched;
        assert!(sched.flush_saves(SAVE_WAIT));
        let blocked = rig.dir.path().join("instances.json.tmp");
        std::fs::create_dir(&blocked).unwrap();
        // The last copy goes, but the file still has it.
        let inst = sched.snapshot().instances[0].id.clone();
        rig.state.remove_instance(&inst).unwrap();
        assert!(!sched.flush_saves(SAVE_WAIT));
        assert!(rig.state.remove_widget("bitcoin-price").is_err());
        assert!(local_on_disk(&rig).contains_key("bitcoin-price"));
        // Once it can be saved, it is: nobody has to change something first.
        std::fs::remove_dir(&blocked).unwrap();
        rig.state.remove_widget("bitcoin-price").unwrap();
        let saved = crate::instances::load(&rig.dir.path().join("instances.json"));
        assert!(saved.instances.iter().all(|i| i.widget != "bitcoin-price"));
    }

    #[tokio::test]
    async fn a_reload_keeps_the_approval_when_the_folders_cannot_be_read() {
        let rig = Rig::start();
        own_bitcoin(&rig);
        let path = rig.dir.path().join("approved-folders.json");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let boot = setup::boot(rig.dir.path());
        let rig = rig.restart(boot);
        let blocked = || rig.state.sched.widgets()["bitcoin-price"].blocked.clone();
        assert_eq!(blocked(), None);
        rig.state.reload_widget("bitcoin-price").unwrap();
        assert_eq!(blocked(), None);
    }

    #[tokio::test]
    async fn a_foreign_widget_in_the_place_of_perchbar_is_not_called_perchbars() {
        let rig = Rig::start();
        own_bitcoin(&rig);
        let place = rig.dir.path().join("widgets").join("bitcoin-price");
        std::fs::create_dir_all(&place).unwrap();
        write_manifest(&place, "bitcoin-price", &[]);
        std::fs::write(place.join("widget.js"), "").unwrap();
        let after = serde_json::json!({"name": "Mine", "bundled": false});
        assert_eq!(after_remove(&rig, "bitcoin-price"), after);
        let view = rig.state.get_state().unwrap();
        let own = view.widgets.iter().find(|w| w.id == "bitcoin-price");
        assert_eq!(own.unwrap().bundled, None);
        // It can still be replaced, like an edited one of Perchbar.
        rig.state.remove_widget("bitcoin-price").unwrap();
        let dir = local_folder(&rig, "bitcoin-price", &[]);
        let report = rig.state.inspect_folder(&path_str(&dir)).unwrap();
        assert_eq!(report.errors, Vec::<String>::new());
        assert_eq!(
            report.replaces.unwrap().bundled.as_deref(),
            Some("Bitcoin Price")
        );
    }

    #[tokio::test]
    async fn remove_widget_save_failure_changes_nothing() {
        let rig = Rig::start();
        let dir = local_folder(&rig, "mine", &[]);
        rig.state
            .install_local(&path_str(&dir), &network(&[]), false)
            .unwrap();
        let inst = rig.state.add_instance("mine").unwrap();
        // The temporary file cannot be written: a folder is in the way.
        std::fs::create_dir(rig.dir.path().join("local.json.tmp")).unwrap();
        assert!(rig.state.remove_widget("mine").is_err());
        let view = rig.state.get_state().unwrap();
        assert!(view.instances.iter().any(|i| i.id == inst));
        assert!(view.widgets.iter().any(|w| w.id == "mine" && w.local));
        assert!(local_on_disk(&rig).contains_key("mine"));
        assert!(approved_on_disk(&rig, "mine").is_some());
    }

    #[tokio::test]
    async fn failed_install_leaves_no_approval_on_disk() {
        for blocked in [
            "local.json.tmp",
            "approvals.json.tmp",
            "approved-folders.json.tmp",
        ] {
            let rig = Rig::start();
            let dir = local_folder(&rig, "mine", &["a.example.com"]);
            write_media_manifest(&dir, "mine", &["a.example.com"]);
            std::fs::create_dir(rig.dir.path().join(blocked)).unwrap();
            let shown = Permissions {
                media: true,
                ..network(&["a.example.com"])
            };
            assert!(
                rig.state
                    .install_local(&path_str(&dir), &shown, false)
                    .is_err(),
                "{blocked}"
            );
            assert_eq!(approved_on_disk(&rig, "mine"), None, "{blocked}");
            assert!(!local_on_disk(&rig).contains_key("mine"), "{blocked}");
            assert!(!rig.state.sched.widgets().contains_key("mine"), "{blocked}");
            // In memory too: the id is free.
            std::fs::remove_dir(rig.dir.path().join(blocked)).unwrap();
            rig.state
                .install_local(&path_str(&dir), &shown, false)
                .unwrap();
        }
    }

    #[tokio::test]
    async fn unreadable_registry_refuses_changes() {
        for name in ["approvals.json", "approved-folders.json"] {
            let rig = Rig::start_prepared(|data| {
                std::fs::create_dir(data.join(name)).unwrap();
                std::fs::write(data.join(name).join("keep"), "x").unwrap();
            });
            let dir = local_folder(&rig, "mine", &[]);
            let e = rig
                .state
                .install_local(&path_str(&dir), &network(&[]), false)
                .unwrap_err();
            let path = rig.dir.path().join(name);
            let named = format!("could not read {} at startup", path.display());
            assert!(e.message.contains(&named), "{}", e.message);
            assert!(
                e.message.contains("Restart Perchbar first"),
                "{}",
                e.message
            );
            assert!(rig.dir.path().join(name).join("keep").is_file());
            assert!(!rig.dir.path().join("local.json").exists());
        }
    }

    #[tokio::test]
    async fn their_own_widget_can_take_the_place_of_a_bundled_one() {
        let rig = Rig::start();
        let boot = setup::boot(rig.dir.path());
        let rig = rig.restart(boot);
        let view = rig.state.get_state().unwrap();
        let inst = view.instances.iter().find(|i| i.widget == "bitcoin-price");
        let inst = inst.unwrap().id.clone();
        let dir = local_folder(&rig, "bitcoin-price", &["mine.example.com"]);
        let hosts = network(&["mine.example.com"]);
        let report = serde_json::to_value(rig.state.inspect_folder(&path_str(&dir)).unwrap());
        let report = report.unwrap();
        assert_eq!(report["errors"], json!([]));
        assert_eq!(report["replaces"]["bundled"], "Bitcoin Price");
        assert_eq!(report["replaces"]["instances"], 1);
        // Only after they confirm it.
        assert!(rig
            .state
            .install_local(&path_str(&dir), &hosts, false)
            .is_err());
        assert!(!local_on_disk(&rig).contains_key("bitcoin-price"));
        rig.state
            .install_local(&path_str(&dir), &hosts, true)
            .unwrap();
        let entry = rig.state.sched.widgets()["bitcoin-price"].clone();
        assert_eq!(entry.manifest.name, "Mine");
        assert_eq!(entry.approved, hosts);
        let view = rig.state.get_state().unwrap();
        assert!(view.instances.iter().any(|i| i.id == inst));
        // It stays after a restart, and Remove brings the other one back.
        let boot = setup::boot(rig.dir.path());
        let rig = rig.restart(boot);
        assert_eq!(
            rig.state.sched.widgets()["bitcoin-price"].manifest.name,
            "Mine"
        );
        rig.state.remove_widget("bitcoin-price").unwrap();
        let entry = rig.state.sched.widgets()["bitcoin-price"].clone();
        assert_eq!(entry.manifest.name, "Bitcoin Price");
        assert_eq!(entry.blocked, None);
    }

    #[tokio::test(start_paused = true)]
    async fn their_own_widget_never_gets_the_keys_of_perchbars() {
        type Seen = Arc<Mutex<Vec<(String, bool)>>>;
        let start = |dir: tempfile::TempDir, seen: &Seen| {
            let seen = seen.clone();
            let boot = setup::boot(dir.path());
            Rig::start_in(dir, boot.widgets, boot.data, |_| {
                Arc::new(move |ctx| {
                    let has_key = ctx.settings.contains_key("finnhubKey");
                    let run = (ctx.manifest.name.clone(), has_key);
                    seen.lock().unwrap().push(run);
                    Box::pin(async { Ok::<_, RunError>(out("x")) })
                })
            })
        };
        let wait = || tokio::time::sleep(Duration::from_secs(5));
        let seen = Seen::default();
        let rig = start(tempfile::tempdir().unwrap(), &seen);
        let shown = rig.state.add_instance("rotating-prices").unwrap();
        let hidden = rig.state.add_instance("rotating-prices").unwrap();
        for inst in [&shown, &hidden] {
            let key = "made-up-key";
            rig.state.set_secret(inst, "finnhubKey", key).unwrap();
        }
        rig.state.sched.set_hidden(&hidden, true);
        let dir = local_folder(&rig, "rotating-prices", &[]);
        let json = json!({
            "id": "rotating-prices", "name": "Mine", "formatVersion": 1,
            "settings": [{"key": "finnhubKey", "label": "Key", "kind": "secret"}]
        });
        std::fs::write(dir.join("widget.json"), json.to_string()).unwrap();
        let report = rig.state.inspect_folder(&path_str(&dir)).unwrap();
        assert!(report.replaces.unwrap().secrets);
        // Only after they confirm it.
        let keys = |rig: &Rig, inst: &str| rig.state.secrets.keys_set(inst).len();
        let install = |replace| {
            let none = network(&[]);
            rig.state.install_local(&path_str(&dir), &none, replace)
        };
        assert!(install(false).is_err());
        assert_eq!((keys(&rig, &shown), keys(&rig, &hidden)), (1, 1));
        install(true).unwrap();
        assert_eq!((keys(&rig, &shown), keys(&rig, &hidden)), (0, 0));
        wait().await;
        let rig = start(rig.dir, &seen);
        rig.state.sched.set_hidden(&hidden, false);
        wait().await;
        let runs = seen.lock().unwrap().clone();
        assert!(runs.contains(&("Mine".to_string(), false)), "{runs:?}");
        assert!(!runs.contains(&("Mine".to_string(), true)), "{runs:?}");
        let view = rig.state.get_state().unwrap();
        assert!(view.instances.iter().any(|i| i.id == shown));
    }

    #[tokio::test]
    async fn a_key_that_cannot_be_deleted_stops_the_replace() {
        let rig = Rig::start();
        let boot = setup::boot(rig.dir.path());
        let rig = rig.restart(boot);
        let inst = rig.state.add_instance("rotating-prices").unwrap();
        rig.state
            .set_secret(&inst, "finnhubKey", "made-up-key")
            .unwrap();
        // A folder in the place of the file cannot be deleted as a file.
        let secrets = rig.dir.path().join("secrets");
        let file = std::fs::read_dir(&secrets).unwrap().next().unwrap();
        let file = file.unwrap().path();
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        let dir = local_folder(&rig, "rotating-prices", &[]);
        let none = network(&[]);
        let replaced = rig.state.install_local(&path_str(&dir), &none, true);
        assert!(replaced.unwrap_err().message.contains("API keys"));
        assert!(!local_on_disk(&rig).contains_key("rotating-prices"));
        let entry = rig.state.sched.widgets()["rotating-prices"].clone();
        assert_eq!(entry.manifest.name, "Rotating Prices");
    }

    /// Starts like Perchbar does, with a Rotating Prices whose `finnhubKey`
    /// is still in instances.json because Windows could not store it.
    fn start_with_leftover(key: Value, runner: Runner) -> (Rig, String) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("instances.json");
        let mut boot = setup::boot(dir.path());
        let manifest = boot.widgets["rotating-prices"].manifest.clone();
        let inst = boot.data.new_instance(&manifest);
        let saved = boot.data.instances.iter_mut().find(|i| i.id == inst);
        let saved = saved.unwrap();
        saved.settings.insert("finnhubKey".into(), key);
        saved.max_width = Some(123);
        crate::instances::save(&file, &boot.data).unwrap();
        // A file in the place of the folder: no key can be stored.
        let secrets = dir.path().join("secrets");
        let _ = std::fs::remove_dir_all(&secrets);
        std::fs::write(&secrets, "").unwrap();
        let boot = setup::boot(dir.path());
        std::fs::remove_file(&secrets).unwrap();
        let rig = Rig::start_in(dir, boot.widgets, boot.data, |_| runner);
        (rig, inst)
    }

    fn quiet() -> Runner {
        Arc::new(|_| Box::pin(async { Ok::<_, RunError>(out("x")) }))
    }

    fn saved_instances(rig: &Rig) -> Instances {
        crate::instances::load(&rig.dir.path().join("instances.json"))
    }

    fn file_has(rig: &Rig, text: &str) -> bool {
        let file = rig.dir.path().join("instances.json");
        std::fs::read_to_string(file).unwrap().contains(text)
    }

    #[tokio::test(start_paused = true)]
    async fn their_own_widget_never_gets_a_key_that_was_not_stored() {
        let kinds = [
            json!([{"key": "finnhubKey", "label": "Key", "kind": "secret"}]),
            json!([{"key": "finnhubKey", "label": "Key", "kind": "text"}]),
            json!([]),
        ];
        for settings in kinds {
            type Seen = Arc<Mutex<Vec<(String, Map<String, Value>)>>>;
            let seen = Seen::default();
            let record = seen.clone();
            let runner: Runner = Arc::new(move |ctx| {
                let run = (ctx.manifest.name.clone(), ctx.settings.clone());
                record.lock().unwrap().push(run);
                Box::pin(async { Ok::<_, RunError>(out("x")) })
            });
            let (rig, inst) = start_with_leftover(json!("made-up-key"), runner.clone());
            assert!(file_has(&rig, "made-up-key"));
            let before = rig.state.sched.snapshot();
            let dir = local_folder(&rig, "rotating-prices", &[]);
            let json = json!({
                "id": "rotating-prices", "name": "Mine", "formatVersion": 1,
                "settings": settings
            });
            std::fs::write(dir.join("widget.json"), json.to_string()).unwrap();
            rig.state
                .install_local(&path_str(&dir), &network(&[]), true)
                .unwrap();

            // Only the key is gone, in memory and in the file.
            let mut expected = before.clone();
            let old = expected.instances.iter_mut().find(|i| i.id == inst);
            let old = old.unwrap();
            assert!(old.settings.remove("finnhubKey").is_some());
            assert!(!old.settings.is_empty());
            assert_eq!(old.max_width, Some(123));
            assert_eq!(rig.state.sched.snapshot(), expected);
            assert_eq!(saved_instances(&rig), expected);

            // It does not get the key now, nor after a restart.
            tokio::time::sleep(Duration::from_secs(5)).await;
            let boot = setup::boot(rig.dir.path());
            let rig = Rig::start_in(rig.dir, boot.widgets, boot.data, |_| runner);
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert!(rig.state.secrets.keys_set(&inst).is_empty());
            let runs = seen.lock().unwrap().clone();
            let mine: Vec<_> = runs.iter().filter(|(name, _)| name == "Mine").collect();
            assert!(mine.len() >= 2, "{runs:?}");
            for (_, settings) in mine {
                assert!(!settings.contains_key("finnhubKey"), "{settings:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_replace_clears_a_key_that_is_only_in_the_file() {
        let (rig, inst) = start_with_leftover(json!("made-up-key"), quiet());
        // The key was stored at the start, but instances.json not saved.
        let file = rig.dir.path().join("instances.json");
        let mut boot = setup::boot(rig.dir.path());
        assert!(!file_has(&rig, "made-up-key"));
        let mut old = boot.data.clone();
        let saved = old.instances.iter_mut().find(|i| i.id == inst).unwrap();
        saved
            .settings
            .insert("finnhubKey".into(), json!("made-up-key"));
        crate::instances::save(&file, &old).unwrap();
        boot.data.normalize(&boot.widgets.keys().cloned().collect());
        let rig = rig.restart(boot);
        assert!(file_has(&rig, "made-up-key"));

        let dir = local_folder(&rig, "rotating-prices", &[]);
        rig.state
            .install_local(&path_str(&dir), &network(&[]), true)
            .unwrap();
        assert!(!file_has(&rig, "made-up-key"));
    }

    #[tokio::test]
    async fn a_taskbar_that_cannot_be_saved_stops_the_replace() {
        let (rig, inst) = start_with_leftover(json!("made-up-key"), quiet());
        rig.state
            .set_secret(&inst, "sparceroKey", "made-up-other")
            .unwrap();
        // A folder is in the way of the temporary file.
        let blocked = rig.dir.path().join("instances.json.tmp");
        std::fs::create_dir(&blocked).unwrap();
        let dir = local_folder(&rig, "rotating-prices", &[]);
        let install = || {
            let none = network(&[]);
            rig.state.install_local(&path_str(&dir), &none, true)
        };
        // Trying again does not get past it either.
        for _ in 0..2 {
            let e = install().unwrap_err();
            assert!(e.message.contains("not replaced"), "{}", e.message);
            assert!(!local_on_disk(&rig).contains_key("rotating-prices"));
            let entry = rig.state.sched.widgets()["rotating-prices"].clone();
            assert_eq!(entry.manifest.name, "Rotating Prices");
            // The stored keys are not deleted for nothing.
            assert_eq!(rig.state.secrets.keys_set(&inst), ["sparceroKey"]);
            // Nor is the other one: the widget that stays still uses it.
            let data = rig.state.sched.snapshot();
            let kept = find_instance(&data, &inst).unwrap();
            assert_eq!(kept.settings["finnhubKey"], "made-up-key");
        }
        std::fs::remove_dir(&blocked).unwrap();
        install().unwrap();
        assert!(!file_has(&rig, "made-up-key"));
    }

    #[tokio::test]
    async fn a_replace_that_is_refused_anyway_deletes_no_keys() {
        for name in ["local.json", "approvals.json", "approved-folders.json"] {
            let (rig, inst) = start_with_leftover(json!("made-up-key"), quiet());
            rig.state
                .set_secret(&inst, "sparceroKey", "made-up-other")
                .unwrap();
            // A start that cannot read this file.
            let path = rig.dir.path().join(name);
            let _ = std::fs::remove_file(&path);
            std::fs::create_dir(&path).unwrap();
            let widgets = rig.state.sched.widgets();
            let data = rig.state.sched.snapshot();
            let rig = Rig::start_in(rig.dir, widgets, data, |_| quiet());
            let dir = local_folder(&rig, "rotating-prices", &[]);
            let replaced = rig
                .state
                .install_local(&path_str(&dir), &network(&[]), true);
            let e = replaced.unwrap_err();
            assert!(e.message.contains("at startup"), "{}", e.message);
            assert_eq!(rig.state.secrets.keys_set(&inst), ["sparceroKey"], "{name}");
            let data = rig.state.sched.snapshot();
            let kept = find_instance(&data, &inst).unwrap();
            assert_eq!(kept.settings["finnhubKey"], "made-up-key", "{name}");
        }
    }

    #[tokio::test]
    async fn the_question_counts_keys_that_cannot_be_read() {
        let rig = Rig::start();
        let boot = setup::boot(rig.dir.path());
        let rig = rig.restart(boot);
        let inst = rig.state.add_instance("rotating-prices").unwrap();
        let secrets = rig.dir.path().join("secrets");
        std::fs::create_dir_all(&secrets).unwrap();
        std::fs::write(secrets.join(format!("{inst}.bin")), "damaged").unwrap();
        let dir = local_folder(&rig, "rotating-prices", &[]);
        let report = rig.state.inspect_folder(&path_str(&dir)).unwrap();
        assert!(report.replaces.unwrap().secrets);
    }

    #[tokio::test]
    async fn the_question_counts_a_key_that_was_not_stored() {
        for (key, counts) in [
            (json!("made-up-key"), true),
            (json!(12345), true),
            (json!(""), false),
            (Value::Null, false),
        ] {
            // Put in later: a start drops an empty one.
            let (rig, inst) = start_with_leftover(json!("made-up-key"), quiet());
            let put = |data: &mut Instances| {
                let i = find_instance_mut(data, &inst)?;
                i.settings.insert("finnhubKey".into(), key.clone());
                Ok(())
            };
            rig.state.edit(put).unwrap();
            let dir = local_folder(&rig, "rotating-prices", &[]);
            let report = rig.state.inspect_folder(&path_str(&dir)).unwrap();
            assert_eq!(report.replaces.unwrap().secrets, counts, "{key}");
        }
    }

    #[tokio::test]
    async fn their_own_widget_does_not_take_the_place_of_another_folder() {
        let rig = Rig::start();
        let installed = rig.dir.path().join("widgets").join("theirs");
        std::fs::create_dir_all(&installed).unwrap();
        write_manifest(&installed, "theirs", &[]);
        std::fs::write(installed.join("widget.js"), "").unwrap();
        let boot = setup::boot(rig.dir.path());
        let rig = rig.restart(boot);
        let dir = local_folder(&rig, "theirs", &[]);
        let report = rig.state.inspect_folder(&path_str(&dir)).unwrap();
        assert!(!report.errors.is_empty());
        let e = rig
            .state
            .install_local(&path_str(&dir), &network(&[]), true);
        assert!(e.is_err());
    }

    /// The way out that the page gives for a damaged local.json.
    #[tokio::test]
    async fn after_removing_a_damaged_list_their_widgets_come_back() {
        let rig = Rig::start();
        let dir = local_folder(&rig, "mine", &["a.example.com"]);
        let hosts = network(&["a.example.com"]);
        rig.state
            .install_local(&path_str(&dir), &hosts, false)
            .unwrap();
        assert_eq!(rig.state.get_state().unwrap().local_unreadable, None);
        let mut data = Instances::default();
        let inst = data.new_instance(&manifest::load(&dir).unwrap());
        data.instances[0]
            .settings
            .insert("city".into(), json!("Utrecht"));
        let list = rig.dir.path().join("local.json");
        assert!(rig
            .state
            .sched
            .flush_saves(std::time::Duration::from_secs(5)));
        crate::instances::save(&rig.dir.path().join("instances.json"), &data).unwrap();
        std::fs::write(&list, "{ broken").unwrap();

        // A start with the damaged list: the page gives its full path.
        let boot = setup::boot(rig.dir.path());
        assert!(!boot.widgets.contains_key("mine"));
        let rig = rig.restart(boot);
        let view = rig.state.get_state().unwrap();
        assert_eq!(view.local_unreadable, Some(list.display().to_string()));
        let e = rig.state.install_local(&path_str(&dir), &hosts, true);
        let e = e.unwrap_err().message;
        assert!(e.contains(&list.display().to_string()), "{e}");

        // They delete it, start again and load the folder.
        std::fs::remove_file(&list).unwrap();
        let boot = setup::boot(rig.dir.path());
        let rig = rig.restart(boot);
        assert_eq!(rig.state.get_state().unwrap().local_unreadable, None);
        rig.state
            .install_local(&path_str(&dir), &hosts, true)
            .unwrap();
        let view = rig.state.get_state().unwrap();
        let back = view.instances.iter().find(|i| i.id == inst).unwrap();
        assert_eq!(back.settings["city"], "Utrecht");
        assert!(!back.hidden);
        assert_ne!(back.status.state, "blocked");
        assert!(view.order.contains(&inst));
    }

    #[test]
    fn status_view_from_slot_state() {
        let v = StatusView::from_state(&SlotState::Ok(out("BTC $1")));
        assert_eq!(v.state, "ok");
        assert_eq!(v.text.as_deref(), Some("BTC $1"));
        assert_eq!(v.message, None);

        let v = StatusView::from_state(&SlotState::Stale(out("old")));
        assert_eq!(v.state, "stale");
        assert_eq!(v.text.as_deref(), Some("old"));

        let v = StatusView::from_state(&SlotState::Error {
            message: "boom".into(),
            last: None,
        });
        assert_eq!(v.state, "error");
        assert_eq!(v.message.as_deref(), Some("boom"));
        assert_eq!(v.text, None);

        let v = StatusView::from_state(&SlotState::Loading);
        assert_eq!(v.state, "loading");

        // The same after a failed run: it is still hidden for that reason.
        let hide = crate::display::parse(json!({"hide": "Nothing is playing"})).unwrap();
        for state in [SlotState::Ok(hide.clone()), SlotState::Stale(hide)] {
            let v = StatusView::from_state(&state);
            assert_eq!(v.state, "hiding");
            assert_eq!(v.message.as_deref(), Some("Nothing is playing"));
            assert_eq!(v.text, None);
        }

        // A text inside a stack is found too.
        let stacked = Output {
            frames: vec![Frame {
                blocks: vec![Block::Stack {
                    top: Box::new(Block::Ring {
                        value: 0.5,
                        color: Color::Default,
                    }),
                    bottom: Box::new(Block::Text {
                        value: "50%".into(),
                        color: Color::Default,
                        size: TextSize::Small,
                        width: None,
                        scroll: false,
                        action: None,
                        label: None,
                        disabled: false,
                    }),
                }],
                tooltip: None,
                key: None,
            }],
            rotate: None,
            key: None,
            hide: None,
        };
        let v = StatusView::from_state(&SlotState::Ok(stacked));
        assert_eq!(v.text.as_deref(), Some("50%"));
    }
}
