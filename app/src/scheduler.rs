//! Runs each visible widget instance on its refresh interval and publishes
//! the resulting `StripModel` whenever it changes.
//!
//! One tokio task per visible instance: wait, run, record the result, repeat.
//! Because the task awaits each run before looping, runs of one instance can
//! never overlap. `refresh_now` uses `Notify::notify_one`, which stores at most
//! one permit, so a request made during a run queues exactly one follow-up.
//! A click on a button (`click`) waits in a queue of its own and always gets
//! its own run. A change in what is playing or in the devices
//! (`media_changed`, `battery_changed`) waits apart from both, because it
//! must not bring a run forward after a failure.
//! A widget that sees the load of the PC may run every 2 seconds, so it waits
//! while nobody can see it (`on_screen`).
//! At most `MAX_CONCURRENT_RUNS` runs execute at once across all instances.
//!
//! All waiting is done with timers (no polling), so an idle scheduler uses no CPU.
//!
//! Must be started from inside a tokio runtime. The `publish` callback runs
//! after the state lock is released (calls are serialised, in generation
//! order), so handle methods are safe to call from other threads while it
//! runs. It must still not call back into the `SchedulerHandle` itself.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::{watch, Notify, Semaphore};
use tokio::task::JoinHandle;

use crate::battery::{Battery, Device};
use crate::display::Output;
use crate::instances::{self, Instances};
use crate::load::Load;
use crate::logbook::{LogBook, LogLevel};
use crate::manifest::SettingKind;
use crate::manifest::{Manifest, Permissions};
use crate::media::Media;
use crate::paths;
use crate::sandbox::{self, HttpClient, Limits, LoadRun, MediaRun, RunContext, RunError};
use crate::secrets::{Redactor, SecretLoad, SecretStore};
use crate::strip::model::{Member, Slot, SlotKind, SlotState, StripModel};

const MAX_CONCURRENT_RUNS: usize = 4;
const MAX_BACKOFF_SECS: u64 = 600;
/// Clicks that wait for their run, per instance; more are dropped.
pub const MAX_WAITING_CLICKS: usize = 5;
const MAX_START_JITTER_MS: u64 = 2000;
/// How long `shutdown` waits for a pending instances.json write.
const SHUTDOWN_SAVE_WAIT: Duration = Duration::from_secs(1);

pub type RunFuture = Pin<Box<dyn Future<Output = Result<Output, RunError>> + Send>>;
/// Performs one widget run. Injectable so tests can fake the sandbox.
pub type Runner = Arc<dyn Fn(RunContext) -> RunFuture + Send + Sync>;

/// The real runner. Widget JS is synchronous and can occupy a thread for up to
/// the 10 s timeout, so each run goes to tokio's blocking pool (via
/// `spawn_blocking`, driving the sandbox future with `Handle::block_on`)
/// instead of stalling an async worker thread. Call from inside a runtime.
pub fn sandbox_runner() -> Runner {
    let handle = tokio::runtime::Handle::current();
    Arc::new(move |ctx: RunContext| {
        let handle = handle.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || handle.block_on(sandbox::run(ctx)))
                .await
                .unwrap_or_else(|e| Err(RunError::Script(format!("run aborted: {e}"))))
        })
    })
}

/// Writes `instances.json`. Injectable so tests can make the disk slow.
pub type Writer = Arc<dyn Fn(&Path, &Instances) -> std::io::Result<()> + Send + Sync>;

#[derive(Default)]
struct SaverState {
    /// The newest snapshot not yet written.
    latest: Option<Instances>,
    writing: bool,
    /// The last write failed, so the file is behind.
    failed: bool,
    closed: bool,
}

/// Persists `instances.json` on its own thread, so callers (the strip thread
/// among them) never wait for the disk. Snapshots are submitted in the order
/// the state changed; the thread always writes the newest one and skips any
/// it was too slow to write, so the file ends up matching the last change.
///
/// If the thread cannot start, `submit` writes synchronously instead: disk
/// I/O on the caller is the lesser evil next to losing changes.
struct Saver {
    state: Arc<(Mutex<SaverState>, Condvar)>,
    /// Set only when the thread failed to start.
    fallback: Option<(PathBuf, Writer)>,
}

/// Starts a job on a new thread. Injectable so tests can make it fail.
type SpawnJob = Box<dyn FnOnce() + Send>;

impl Saver {
    fn start(path: PathBuf, writer: Writer) -> Saver {
        Self::start_with(path, writer, |job: SpawnJob| {
            std::thread::Builder::new()
                .name("perchbar-saver".into())
                .spawn(job)
                .map(|_| ())
        })
    }

    fn start_with(
        path: PathBuf,
        writer: Writer,
        spawn: impl FnOnce(SpawnJob) -> std::io::Result<()>,
    ) -> Saver {
        let state: Arc<(Mutex<SaverState>, Condvar)> = Arc::default();
        let shared = Arc::clone(&state);
        let (thread_path, thread_writer) = (path.clone(), writer.clone());
        let spawned = spawn(Box::new(move || {
            let (path, writer) = (thread_path, thread_writer);
            {
                let (lock, cv) = &*shared;
                let mut s = lock.lock().unwrap_or_else(|p| p.into_inner());
                loop {
                    if let Some(snapshot) = s.latest.take() {
                        s.writing = true;
                        drop(s);
                        let written = writer(&path, &snapshot);
                        if let Err(e) = &written {
                            log::warn!("cannot save instances: {e}");
                        }
                        s = lock.lock().unwrap_or_else(|p| p.into_inner());
                        s.writing = false;
                        s.failed = written.is_err();
                        cv.notify_all();
                    } else if s.closed {
                        return;
                    } else {
                        s = cv.wait(s).unwrap_or_else(|p| p.into_inner());
                    }
                }
            }
        }));
        let fallback = match spawned {
            Ok(()) => None,
            Err(e) => {
                log::warn!("cannot start the instances saver ({e}); saving synchronously");
                Some((path, writer))
            }
        };
        Saver { state, fallback }
    }

    /// Queues a snapshot. Never blocks on the disk, except in the fallback
    /// mode where there is no saver thread.
    fn submit(&self, snapshot: Instances) {
        let (lock, cv) = &*self.state;
        if let Some((path, writer)) = &self.fallback {
            let written = writer(path, &snapshot);
            if let Err(e) = &written {
                log::warn!("cannot save instances: {e}");
            }
            lock.lock().unwrap_or_else(|p| p.into_inner()).failed = written.is_err();
            return;
        }
        lock.lock().unwrap_or_else(|p| p.into_inner()).latest = Some(snapshot);
        cv.notify_all();
    }

    /// Whether the last write failed and nothing newer is on its way.
    fn failed(&self) -> bool {
        let s = self.state.0.lock().unwrap_or_else(|p| p.into_inner());
        s.failed && s.latest.is_none() && !s.writing
    }

    /// Waits up to `timeout` for queued snapshots to reach the disk. Returns
    /// whether the file has the newest one.
    fn flush(&self, timeout: Duration) -> bool {
        let (lock, cv) = &*self.state;
        let deadline = std::time::Instant::now() + timeout;
        let mut s = lock.lock().unwrap_or_else(|p| p.into_inner());
        while s.latest.is_some() || s.writing {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            s = cv
                .wait_timeout(s, left)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
        !s.failed
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        let (lock, cv) = &*self.state;
        lock.lock().unwrap_or_else(|p| p.into_inner()).closed = true;
        cv.notify_all();
    }
}

/// Wait before the next run: `refresh` seconds with no failures, otherwise
/// `refresh * 2^failures` capped at 600 seconds. The cap never brings a run
/// forward: a service that refuses a widget with a longer `refresh` must not
/// be asked more often. Only when the last run was `offline`, so no service
/// was asked anything, may it come back sooner than `refresh`.
pub fn next_delay(refresh: u32, consecutive_failures: u32, offline: bool) -> Duration {
    if consecutive_failures == 0 {
        return Duration::from_secs(u64::from(refresh));
    }
    let factor = 1u64 << consecutive_failures.min(20);
    let backoff = (u64::from(refresh) * factor).min(MAX_BACKOFF_SECS);
    let least = if offline { 0 } else { u64::from(refresh) };
    Duration::from_secs(backoff.max(least))
}

/// One installed widget as the scheduler sees it.
#[derive(Debug, Clone)]
pub struct WidgetEntry {
    pub manifest: Arc<Manifest>,
    pub dir: PathBuf,
    /// The permissions the user approved; runs use these, not the manifest's.
    pub approved: Permissions,
    /// Why the widget may not run (shown as the instances' error), if so.
    pub blocked: Option<String>,
}

impl WidgetEntry {
    /// A widget that runs with exactly what its manifest declares (the
    /// bundled templates).
    pub fn bundled(manifest: Arc<Manifest>, dir: PathBuf) -> WidgetEntry {
        WidgetEntry {
            approved: manifest.permissions.clone(),
            manifest,
            dir,
            blocked: None,
        }
    }
}

/// A `WidgetEntry` with its folder shared, so slots can point at it cheaply.
struct Widget {
    manifest: Arc<Manifest>,
    dir: Arc<PathBuf>,
    approved: Permissions,
    blocked: Option<String>,
}

impl From<WidgetEntry> for Widget {
    fn from(e: WidgetEntry) -> Widget {
        Widget {
            manifest: e.manifest,
            dir: Arc::new(e.dir),
            approved: e.approved,
            blocked: e.blocked,
        }
    }
}

struct Running {
    notify: Arc<Notify>,
    /// The actions of clicks that wait for their run. There is a permit in
    /// `notify` while there are any.
    clicks: VecDeque<String>,
    /// The widget may see what is playing.
    media: bool,
    /// The widget may see the battery of devices.
    battery: bool,
    /// The widget may see the load of the PC.
    load: bool,
    /// What it may see changed.
    changed: Arc<Notify>,
    /// Whether it may run by itself. Off for a widget that sees the load
    /// while nobody can see that widget.
    awake: watch::Sender<bool>,
    task: JoinHandle<()>,
}

struct Inner {
    /// Installed widgets. Can change at runtime (`upsert_widget`, `remove_widget`).
    widgets: HashMap<String, Widget>,
    data: Instances,
    states: HashMap<String, SlotState>,
    /// See `StripModel::ran_at`.
    ran_at: HashMap<String, Instant>,
    /// Why instances hide, as of the last model. The strip has nothing of
    /// them, but the settings window shows it.
    hiding: HashMap<String, String>,
    model: StripModel,
    tasks: HashMap<String, Running>,
    /// Per-instance run guards. They outlive the loop task, so a run that is
    /// still executing after a stop blocks the next loop from starting another.
    guards: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
    /// Per-instance run epochs, bumped whenever the instance's loop is
    /// stopped. A run records the epoch it started in; if the epoch has moved
    /// on by the time it ends, its result is discarded.
    epochs: HashMap<String, u64>,
    /// What the strip said last. `None` until it says something.
    on_screen: Option<OnScreen>,
}

impl Running {
    /// The click the run that starts now is for, if any. A run answers every
    /// request from before it, so their permit goes; the clicks that are left
    /// get a new one.
    fn take_click(&mut self) -> Option<String> {
        let action = self.clicks.pop_front()?;
        std::pin::pin!(self.notify.notified()).enable();
        if !self.clicks.is_empty() {
            self.notify.notify_one();
        }
        Some(action)
    }
}

impl Inner {
    fn is_visible(&self, inst: &instances::Instance) -> bool {
        !inst.hidden && self.widgets.contains_key(&inst.widget)
    }

    /// Stops the instance's loop (if any) and moves its epoch on, so a run
    /// still in flight cannot store its result.
    fn stop(&mut self, id: &str) {
        if let Some(running) = self.tasks.remove(id) {
            running.task.abort();
        }
        *self.epochs.entry(id.to_string()).or_default() += 1;
    }

    /// Wakes the widgets that someone can see and lets the others wait. One
    /// without any output yet gets that first, and one that hides itself is
    /// not on the strip but has to find out when to come back.
    fn wake_seen(&self) {
        for (id, running) in &self.tasks {
            let state = self.states.get(id);
            let awake = !running.load
                || matches!(state, None | Some(SlotState::Loading))
                || match &self.on_screen {
                    None => true,
                    Some(OnScreen::Nothing) => false,
                    Some(OnScreen::Instances(ids)) => {
                        ids.contains(id) || state.is_some_and(|s| s.hiding().is_some())
                    }
                };
            running
                .awake
                .send_if_modified(|was| std::mem::replace(was, awake) != awake);
        }
    }

    fn epoch(&self, id: &str) -> u64 {
        self.epochs.get(id).copied().unwrap_or(0)
    }

    /// Whether `new` must restart: its widget or effective settings changed.
    fn settings_changed(&self, old: &instances::Instance, new: &instances::Instance) -> bool {
        if old.widget != new.widget {
            return true;
        }
        match self.widgets.get(&new.widget) {
            Some(w) => {
                self.data.effective_settings(old, &w.manifest)
                    != self.data.effective_settings(new, &w.manifest)
            }
            None => old.settings != new.settings,
        }
    }
}

/// What Perchbar itself knows and a widget can get with a permission.
#[derive(Clone)]
pub struct Sources {
    pub media: Arc<dyn Media>,
    pub battery: Arc<dyn Battery>,
    pub load: Arc<dyn Load>,
}

impl Sources {
    /// Nothing at all, for tests that are not about them.
    pub fn none() -> Sources {
        Sources {
            media: Arc::new(crate::media::NoMedia),
            battery: Arc::new(crate::battery::NoBattery),
            load: Arc::new(crate::load::NoLoad),
        }
    }
}

/// What of the strip someone can see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnScreen {
    /// Nobody sees the taskbar.
    Nothing,
    /// These instances, loading or not.
    Instances(HashSet<String>),
}

/// Which sources a running widget may see.
#[derive(Clone, Copy, Default)]
struct Listening {
    media: bool,
    battery: bool,
}

struct Shared {
    /// The runtime the scheduler started in. Loops are spawned through it,
    /// so handle methods work from threads outside the runtime (the strip).
    runtime: tokio::runtime::Handle,
    http: Arc<dyn HttpClient>,
    sources: Sources,
    /// What `sources` were last told. Locked before `inner`, never after.
    listening: Mutex<Listening>,
    runner: Runner,
    semaphore: Arc<Semaphore>,
    publish: Box<dyn Fn(StripModel) + Send + Sync>,
    /// Serialises publish calls so models reach the callback in generation
    /// order. Holds the covers in the last model.
    publish_lock: Mutex<Vec<String>>,
    /// Writes instances.json in the background.
    saver: Saver,
    logbook: LogBook,
    /// Secret settings, overlaid on each run's settings.
    secrets: SecretStore,
    inner: Mutex<Inner>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Listens to each source while a running widget may see it. Called
    /// without the state lock after every change in what runs.
    fn follow_sources(&self) {
        let mut listening = self.listening.lock().unwrap_or_else(|p| p.into_inner());
        // Read here, so that the last of two calls at once is right.
        let want = {
            let inner = self.lock();
            let any = |sees: fn(&Running) -> bool| inner.tasks.values().any(sees);
            Listening {
                media: any(|r| r.media),
                battery: any(|r| r.battery),
            }
        };
        let was = std::mem::replace(&mut *listening, want);
        if want.media != was.media {
            self.sources.media.listen(want.media);
        }
        if want.battery != was.battery {
            self.sources.battery.listen(want.battery);
        }
    }

    /// Runs `f` on the state, then rebuilds the slots. If they, the times
    /// moving bars count from or the reasons to hide changed, bumps the
    /// generation and publishes. The state lock is released before the
    /// callback runs; the publish lock is taken before that release, so
    /// callbacks still arrive in generation order.
    fn update<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        let mut inner = self.lock();
        let result = f(&mut inner);
        inner.wake_seen();
        let slots = self.build_slots(&inner);
        let Inner { ran_at, states, .. } = &mut *inner;
        ran_at
            .retain(|id, _| matches!(states.get(id), Some(SlotState::Ok(_) | SlotState::Stale(_))));
        let reason = |(id, state): (&String, &SlotState)| {
            state.hiding().map(|why| (id.clone(), why.to_string()))
        };
        let hiding = inner.states.iter().filter_map(reason).collect();
        let other_reason = inner.hiding != hiding;
        inner.hiding = hiding;
        if slots != inner.model.slots || inner.ran_at != inner.model.ran_at || other_reason {
            inner.model.slots = slots;
            inner.model.ran_at = inner.ran_at.clone();
            inner.model.generation += 1;
            let model = inner.model.clone();
            let mut shown = self.publish_lock.lock().unwrap_or_else(|p| p.into_inner());
            drop(inner);
            let covers = covers_of(&model.slots);
            (self.publish)(model);
            // After the model: until then the strip shows the ones before.
            if covers != *shown {
                *shown = covers.clone();
                self.sources.media.shown(covers);
            }
        }
        result
    }

    fn build_slots(&self, inner: &Inner) -> Vec<Slot> {
        let find = |id: &str| inner.data.instances.iter().find(|i| i.id == id);
        let state_of = |id: &str| inner.states.get(id).cloned().unwrap_or(SlotState::Loading);
        let dir_of = |inst: &instances::Instance| inner.widgets[&inst.widget].dir.clone();
        let on_strip = |inst: &&instances::Instance| {
            let hiding = inner.states.get(&inst.id).and_then(SlotState::hiding);
            inner.is_visible(inst) && hiding.is_none()
        };
        let mut slots = Vec::new();
        for id in &inner.data.order {
            if let Some(inst) = find(id).filter(on_strip) {
                slots.push(Slot {
                    id: id.clone(),
                    kind: SlotKind::Single {
                        instance_id: id.clone(),
                        widget_dir: dir_of(inst),
                        state: state_of(id),
                        max_width: inst.max_width,
                    },
                });
            } else if let Some(group) = inner.data.groups.iter().find(|g| &g.id == id) {
                let members: Vec<Member> = group
                    .members
                    .iter()
                    .filter_map(|m| find(m).filter(on_strip))
                    .map(|inst| Member {
                        instance_id: inst.id.clone(),
                        widget_dir: dir_of(inst),
                        state: state_of(&inst.id),
                    })
                    .collect();
                if !members.is_empty() {
                    slots.push(Slot {
                        id: id.clone(),
                        kind: SlotKind::Group {
                            interval: group.interval,
                            members,
                        },
                    });
                }
            }
        }
        slots
    }
}

/// The ids of the covers in `slots`.
fn covers_of(slots: &[Slot]) -> Vec<String> {
    let states = slots.iter().flat_map(|slot| match &slot.kind {
        SlotKind::Single { state, .. } => vec![state],
        SlotKind::Group { members, .. } => members.iter().map(|m| &m.state).collect(),
    });
    let outputs = states.filter_map(|state| match state {
        SlotState::Ok(output) | SlotState::Stale(output) => Some(output),
        SlotState::Error { last, .. } => last.as_ref(),
        SlotState::Loading => None,
    });
    outputs.flat_map(Output::covers).map(String::from).collect()
}

/// Brings the running loops and states in line with the data and widgets:
/// hidden instances and those of unknown widgets are stopped and have no
/// state; those of blocked widgets are stopped and show the reason; the rest
/// run (a missing loop is started as Loading; a running one is left alone).
fn reconcile(shared: &Arc<Shared>, inner: &mut Inner) {
    enum Want {
        Off,
        Blocked(String),
        Run,
    }
    let plan: Vec<(String, Want)> = inner
        .data
        .instances
        .iter()
        .map(|inst| {
            let want = match inner.widgets.get(&inst.widget) {
                _ if inst.hidden => Want::Off,
                None => Want::Off,
                Some(w) => match &w.blocked {
                    Some(reason) => Want::Blocked(reason.clone()),
                    None => Want::Run,
                },
            };
            (inst.id.clone(), want)
        })
        .collect();
    let present: HashSet<&str> = plan.iter().map(|(id, _)| id.as_str()).collect();
    let gone: Vec<String> = inner
        .tasks
        .keys()
        .filter(|id| !present.contains(id.as_str()))
        .cloned()
        .collect();
    inner.states.retain(|id, _| present.contains(id.as_str()));
    for id in gone {
        inner.stop(&id);
    }
    for (id, want) in plan {
        match want {
            Want::Off => {
                if inner.tasks.contains_key(&id) {
                    inner.stop(&id);
                }
                inner.states.remove(&id);
            }
            Want::Blocked(message) => {
                if inner.tasks.contains_key(&id) {
                    inner.stop(&id);
                }
                inner.states.insert(
                    id,
                    SlotState::Error {
                        message,
                        last: None,
                    },
                );
            }
            Want::Run => {
                if !inner.tasks.contains_key(&id) {
                    spawn_instance(shared, inner, id);
                }
            }
        }
    }
}

pub struct Scheduler;

impl Scheduler {
    pub fn start(
        widgets: HashMap<String, WidgetEntry>,
        instances: Instances,
        http: Arc<dyn HttpClient>,
        sources: Sources,
        secrets: SecretStore,
        publish: impl Fn(StripModel) + Send + Sync + 'static,
    ) -> SchedulerHandle {
        Self::start_with_runner(
            widgets,
            instances,
            http,
            sources,
            secrets,
            sandbox_runner(),
            paths::instances_file(),
            publish,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_runner(
        widgets: HashMap<String, WidgetEntry>,
        instances: Instances,
        http: Arc<dyn HttpClient>,
        sources: Sources,
        secrets: SecretStore,
        runner: Runner,
        instances_path: PathBuf,
        publish: impl Fn(StripModel) + Send + Sync + 'static,
    ) -> SchedulerHandle {
        Self::start_with_writer(
            widgets,
            instances,
            http,
            sources,
            secrets,
            runner,
            instances_path,
            Arc::new(|p: &Path, d: &Instances| instances::save(p, d)),
            publish,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_writer(
        widgets: HashMap<String, WidgetEntry>,
        instances: Instances,
        http: Arc<dyn HttpClient>,
        sources: Sources,
        secrets: SecretStore,
        runner: Runner,
        instances_path: PathBuf,
        writer: Writer,
        publish: impl Fn(StripModel) + Send + Sync + 'static,
    ) -> SchedulerHandle {
        let shared = Arc::new(Shared {
            runtime: tokio::runtime::Handle::current(),
            http,
            sources,
            listening: Mutex::default(),
            runner,
            semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_RUNS)),
            publish: Box::new(publish),
            publish_lock: Mutex::default(),
            saver: Saver::start(instances_path, writer),
            logbook: LogBook::default(),
            secrets,
            inner: Mutex::new(Inner {
                widgets: widgets
                    .into_iter()
                    .map(|(id, e)| (id, Widget::from(e)))
                    .collect(),
                data: instances,
                states: HashMap::new(),
                ran_at: HashMap::new(),
                hiding: HashMap::new(),
                model: StripModel::default(),
                tasks: HashMap::new(),
                guards: HashMap::new(),
                epochs: HashMap::new(),
                on_screen: None,
            }),
        });
        let mut inner = shared.lock();
        reconcile(&shared, &mut inner);
        // The first model (everything Loading) always goes out.
        inner.model.slots = shared.build_slots(&inner);
        inner.model.generation = 1;
        let model = inner.model.clone();
        let order = shared
            .publish_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        drop(inner);
        (shared.publish)(model);
        drop(order);
        shared.follow_sources();
        SchedulerHandle { shared }
    }
}

fn spawn_instance(shared: &Arc<Shared>, inner: &mut Inner, id: String) {
    inner.states.insert(id.clone(), SlotState::Loading);
    let notify = Arc::new(Notify::new());
    let changed = Arc::new(Notify::new());
    let guard = inner.guards.entry(id.clone()).or_default().clone();
    let instance = inner.data.instances.iter().find(|i| i.id == id);
    let widget = instance.and_then(|i| inner.widgets.get(&i.widget));
    let may = |sees: fn(&Permissions) -> bool| widget.is_some_and(|w| sees(&w.approved));
    let (media, battery) = (may(|p| p.media), may(|p| p.battery));
    let load = may(|p| p.load);
    let (awake, wakes) = watch::channel(true);
    let task = shared.runtime.spawn(instance_loop(
        shared.clone(),
        id.clone(),
        notify.clone(),
        changed.clone(),
        wakes,
        guard,
    ));
    let clicks = VecDeque::new();
    inner.tasks.insert(
        id,
        Running {
            notify,
            clicks,
            media,
            battery,
            load,
            changed,
            awake,
            task,
        },
    );
}

async fn instance_loop(
    shared: Arc<Shared>,
    id: String,
    notify: Arc<Notify>,
    changed: Arc<Notify>,
    awake: watch::Receiver<bool>,
    guard: Arc<tokio::sync::Mutex<()>>,
) {
    let mut wait = Duration::from_millis(rand::random_range(0..=MAX_START_JITTER_MS));
    let mut failures = 0u32;
    let mut last_good: Option<Output> = None;
    loop {
        tokio::select! {
            // In this order: a run for a request also answers a change.
            biased;
            _ = notify.notified() => {}
            // After a failure only the normal retry comes, so a service that
            // refuses the widget is not asked at every song.
            _ = once_awake(&awake, changed.notified()), if failures == 0 => {}
            _ = once_awake(&awake, tokio::time::sleep(wait)) => {}
        }
        // A run left over from before a stop may still be executing; its
        // task holds the guard, so wait for it before starting another.
        let run_guard = guard.clone().lock_owned().await;
        let Some((mut ctx, refresh, epoch)) = make_context(&shared, &id, &notify) else {
            return;
        };
        // Decrypting reads the disk and calls DPAPI: done on the blocking
        // pool, never on an async worker.
        let store = shared.secrets.clone();
        let owner = id.clone();
        let secrets = tokio::task::spawn_blocking(move || store.load(&owner))
            .await
            .unwrap_or(SecretLoad {
                values: Default::default(),
                unreadable: true,
            });
        add_secrets(&mut ctx, secrets);
        // Before the run gets its place: this can take a second or more, and no
        // other widget has to wait for it.
        if ctx.permissions.load {
            ctx.load = Some(LoadRun {
                reading: shared.sources.load.read().await,
                source: shared.sources.load.clone(),
            });
        }
        let Ok(permit) = shared.semaphore.clone().acquire_owned().await else {
            return;
        };
        // As late as possible, and after forgetting the changes so far: the
        // list has them.
        let (may_see_media, may_see_battery) = (ctx.permissions.media, ctx.permissions.battery);
        let private = ctx.permissions.sees_private();
        if may_see_media || may_see_battery {
            std::pin::pin!(changed.notified()).enable();
        }
        ctx.media = may_see_media.then(|| MediaRun {
            sessions: shared.sources.media.sessions(),
            at: tokio::time::Instant::now().into_std(),
            player: shared.sources.media.clone(),
        });
        ctx.battery = may_see_battery.then(|| shared.sources.battery.devices());
        let media_at = ctx.media.as_ref().map(|m| m.at);
        // The run lives in its own task that owns the guard and the permit.
        // Aborting this loop (stop, shutdown) only drops the join handle, so
        // the permit and guard are released when the run itself ends, never
        // earlier. The real runner's blocking work is covered by this too.
        let redactor = ctx.redactor.clone();
        let fut = (shared.runner)(ctx);
        let result = tokio::spawn(async move {
            let _held = (run_guard, permit);
            fut.await
        })
        .await
        .unwrap_or_else(|e| Err(RunError::Script(format!("run aborted: {e}"))));
        // Tokio's clock, so tests can move it.
        let ended = tokio::time::Instant::now().into_std();
        let offline = matches!(result, Err(RunError::Offline(_)));
        // A widget can put a secret into its error message; hide it before
        // the message reaches the log, the log book or the tooltip.
        let failure = result
            .as_ref()
            .err()
            .map(|e| redactor.apply(&e.to_string()));
        let state = match result {
            Ok(mut output) => {
                if !may_see_media {
                    output.forget_covers();
                }
                log::debug!("widget run ok for {id}");
                failures = 0;
                last_good = Some(output.clone());
                SlotState::Ok(output)
            }
            Err(e) => {
                failures = failures.saturating_add(1);
                log::warn!(
                    "widget run failed for {id}: {}",
                    for_log_file(&e, failure.as_deref().unwrap_or_default(), private)
                );
                // The user gets the widget's own message; the kind of error
                // and the line in the script are only in the log.
                let message = redactor.apply(&e.shown());
                match &last_good {
                    Some(prev) => SlotState::Stale(prev.clone()),
                    None => SlotState::Error {
                        message,
                        last: None,
                    },
                }
            }
        };
        shared.update(|inner| {
            // The instance was stopped (removed, hidden, restarted) while the
            // run was in flight: drop the result.
            if inner.epoch(&id) != epoch {
                return;
            }
            if let Some(message) = failure {
                shared.logbook.push(&id, LogLevel::Error, message);
            }
            if let SlotState::Ok(output) = &state {
                if output.has_moving_bar() {
                    // A position is given for when the list was taken.
                    inner.ran_at.insert(id.clone(), media_at.unwrap_or(ended));
                } else {
                    inner.ran_at.remove(&id);
                }
            }
            if let Some(slot) = inner.states.get_mut(&id) {
                *slot = state;
            }
        });
        wait = next_delay(refresh, failures, offline);
    }
}

/// Waits for `reason`, and then until the widget may run by itself.
async fn once_awake(awake: &watch::Receiver<bool>, reason: impl Future<Output = ()>) {
    reason.await;
    // An error means that the loop was stopped.
    let _ = awake.clone().wait_for(|awake| *awake).await;
}

/// What the log file gets of a failed run. An error can quote what the widget
/// was busy with, such as an address with a title in it, so of a widget that
/// sees something private only the kind of error is written. The settings
/// window has the rest, in memory.
fn for_log_file(e: &RunError, failure: &str, private: bool) -> String {
    match private {
        true => format!("{} (more in the log of the widget)", e.kind()),
        false => failure.to_string(),
    }
}

/// Reads the instance's current settings and its widget's approved
/// permissions, and takes the first waiting click. Secrets are added later by
/// `add_secrets`. `None` when the instance or its widget is gone or blocked.
/// `notify` is the one of the loop that asks: a loop that was just replaced
/// must not take a click from the new one.
fn make_context(shared: &Shared, id: &str, notify: &Arc<Notify>) -> Option<(RunContext, u32, u64)> {
    let mut inner = shared.lock();
    let action = inner
        .tasks
        .get_mut(id)
        .filter(|running| Arc::ptr_eq(&running.notify, notify))
        .and_then(Running::take_click);
    let inst = inner.data.instances.iter().find(|i| i.id == id)?;
    let widget = inner
        .widgets
        .get(&inst.widget)
        .filter(|w| w.blocked.is_none())?;
    let manifest = &widget.manifest;
    let ctx = RunContext {
        manifest: manifest.clone(),
        widget_dir: widget.dir.as_ref().clone(),
        instance_id: id.to_string(),
        settings: inner.data.effective_settings(inst, manifest),
        http: shared.http.clone(),
        storage_path: paths::storage_file(id),
        limits: Limits::default(),
        permissions: widget.approved.clone(),
        logbook: shared.logbook.clone(),
        redactor: Arc::default(),
        action,
        // Filled in when the run gets its place.
        media: None,
        battery: None,
        load: None,
    };
    Some((ctx, manifest.refresh, inner.epoch(id)))
}

/// Overlays the stored secrets that the widget has a setting for on the run
/// settings (others may be left from a widget whose place it took) and builds the run's
/// redactor from every stored secret and every `secret`-kind value in the
/// final settings (one that could not be moved out of `instances.json` is
/// still hidden).
fn add_secrets(ctx: &mut RunContext, secrets: SecretLoad) {
    if secrets.unreadable {
        log::debug!(
            "secrets of {} cannot be read; they need to be entered again",
            ctx.instance_id
        );
    }
    let text = |v: &serde_json::Value| match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    let mut hidden: Vec<String> = secrets.values.values().filter_map(text).collect();
    let asked = |key: &String| {
        let mut fields = ctx.manifest.settings.iter();
        fields.any(|f| f.kind == SettingKind::Secret && f.key == *key)
    };
    let values: Vec<_> = secrets
        .values
        .into_iter()
        .filter(|(key, _)| asked(key))
        .collect();
    ctx.settings.extend(values);
    hidden.extend(
        ctx.manifest
            .settings
            .iter()
            .filter(|f| f.kind == SettingKind::Secret)
            .filter_map(|f| ctx.settings.get(&f.key))
            .filter_map(text),
    );
    ctx.redactor = Arc::new(Redactor::new(hidden));
}

/// Cheap to clone; clones drive the same scheduler.
#[derive(Clone)]
pub struct SchedulerHandle {
    shared: Arc<Shared>,
}

impl SchedulerHandle {
    /// Runs the instance now. If a run is already in flight, exactly one more
    /// run follows it. Hidden, blocked or unknown instances are ignored.
    pub fn refresh_now(&self, instance_id: &str) {
        if let Some(running) = self.shared.lock().tasks.get(instance_id) {
            running.notify.notify_one();
        }
    }

    /// Runs the instance once for a click on its button `action`, right away
    /// or after the runs before it. Hidden, blocked and unknown instances
    /// are ignored. Never waits for a run.
    pub fn click(&self, instance_id: &str, action: &str) {
        let mut inner = self.shared.lock();
        let Some(running) = inner.tasks.get_mut(instance_id) else {
            return;
        };
        if running.clicks.len() < MAX_WAITING_CLICKS {
            running.clicks.push_back(action.to_string());
            running.notify.notify_one();
            return;
        }
        drop(inner);
        log::debug!("too many clicks wait for {instance_id}; one is dropped");
    }

    /// What is playing changed: runs every widget that may see it, or once
    /// more after the run it is in. Not one whose last run failed.
    pub fn media_changed(&self) {
        let inner = self.shared.lock();
        for running in inner.tasks.values().filter(|r| r.media) {
            running.changed.notify_one();
        }
    }

    /// A device came or went, or its level changed. As [`Self::media_changed`].
    pub fn battery_changed(&self) {
        let inner = self.shared.lock();
        for running in inner.tasks.values().filter(|r| r.battery) {
            running.changed.notify_one();
        }
    }

    /// The connected devices, or None while no running widget has them read.
    /// Never starts that.
    pub fn battery_devices(&self) -> Option<Vec<Device>> {
        let listening = self.shared.listening.lock();
        let on = listening.unwrap_or_else(|p| p.into_inner()).battery;
        on.then(|| self.shared.sources.battery.devices())
    }

    /// What of the strip someone can see changed. A widget that sees the load
    /// of the PC waits while it is not on screen.
    pub fn on_screen(&self, now: OnScreen) {
        let mut inner = self.shared.lock();
        inner.on_screen = Some(now);
        inner.wake_seen();
    }

    /// The installed widgets, by manifest id.
    pub fn widgets(&self) -> HashMap<String, WidgetEntry> {
        self.shared
            .lock()
            .widgets
            .iter()
            .map(|(id, w)| {
                let entry = WidgetEntry {
                    manifest: w.manifest.clone(),
                    dir: w.dir.as_ref().clone(),
                    approved: w.approved.clone(),
                    blocked: w.blocked.clone(),
                };
                (id.clone(), entry)
            })
            .collect()
    }

    /// A copy of the current instance data.
    pub fn snapshot(&self) -> Instances {
        self.shared.lock().data.clone()
    }

    /// The state of every visible instance (hidden ones and those of unknown
    /// widgets are absent).
    pub fn statuses(&self) -> HashMap<String, SlotState> {
        let inner = self.shared.lock();
        inner
            .data
            .instances
            .iter()
            .filter(|i| inner.is_visible(i))
            .map(|i| {
                let state = inner.states.get(&i.id).cloned();
                (i.id.clone(), state.unwrap_or(SlotState::Loading))
            })
            .collect()
    }

    /// The per-instance log book (widget log lines and run failures).
    pub fn logbook(&self) -> LogBook {
        self.shared.logbook.clone()
    }

    /// Replaces the instance data with `next` (normalized first). Removed or
    /// newly hidden instances stop, new or newly shown ones start as Loading,
    /// and instances whose effective settings changed restart. Order, group
    /// and width changes only republish. Saves in the background.
    ///
    /// A run still in flight for a stopped or restarted instance finishes on
    /// its own and its result is discarded; a restarted loop waits for it, so
    /// runs never overlap.
    pub fn apply(&self, next: Instances) {
        self.edit(|data| *data = next);
    }

    /// Edits a copy of the data under the state lock, then applies it.
    fn edit(&self, f: impl FnOnce(&mut Instances)) -> bool {
        let edited: Result<((), bool), std::convert::Infallible> = self.edit_with(|data| {
            f(data);
            Ok(())
        });
        edited.is_ok_and(|(_, changed)| changed)
    }

    /// Edits a copy of the current data under the state lock and applies it
    /// as `apply` does. When `f` fails nothing changes. Every edit of the
    /// instance data goes through this lock, so edits from the settings
    /// window and the strip never overwrite each other.
    ///
    /// `f` runs under the state lock: it must not call back into the handle.
    pub fn try_edit<T, E>(&self, f: impl FnOnce(&mut Instances) -> Result<T, E>) -> Result<T, E> {
        self.edit_with(f).map(|(out, _)| out)
    }

    /// Runs `f` once no run of the instance is executing: right away when
    /// none is, otherwise on the runtime after the run ends. For cleanup of
    /// a removed instance's files, which a run in flight could write again.
    pub fn when_idle(&self, instance_id: &str, f: impl FnOnce() + Send + 'static) {
        let guard = self.shared.lock().guards.get(instance_id).cloned();
        let Some(guard) = guard else {
            f();
            return;
        };
        match guard.clone().try_lock_owned() {
            Ok(_held) => f(),
            Err(_) => {
                self.shared.runtime.spawn(async move {
                    // `f` is a quick file removal: fine on a worker.
                    let _held = guard.lock_owned().await;
                    f();
                });
            }
        }
    }

    /// The edit itself. Returns `f`'s value and whether the data changed.
    fn edit_with<T, E>(
        &self,
        f: impl FnOnce(&mut Instances) -> Result<T, E>,
    ) -> Result<(T, bool), E> {
        let shared = &self.shared;
        let edited = shared.update(|inner| {
            let mut next = inner.data.clone();
            let out = f(&mut next)?;
            let known: HashSet<String> = inner.widgets.keys().cloned().collect();
            next.normalize(&known);
            if next == inner.data {
                return Ok((out, false));
            }
            let mut removed = Vec::new();
            let mut restart = Vec::new();
            for old in &inner.data.instances {
                match next.instances.iter().find(|i| i.id == old.id) {
                    None => removed.push(old.id.clone()),
                    Some(new) if inner.settings_changed(old, new) => restart.push(old.id.clone()),
                    Some(_) => {}
                }
            }
            inner.data = next;
            for id in &removed {
                inner.stop(id);
                inner.states.remove(id);
                shared.logbook.remove(id);
                // Keep the guard while a run still holds it, so a run can
                // never overlap one from before; drop it otherwise.
                if inner
                    .guards
                    .get(id)
                    .is_some_and(|g| Arc::strong_count(g) == 1)
                {
                    inner.guards.remove(id);
                }
            }
            for id in &restart {
                if inner.tasks.contains_key(id) {
                    inner.stop(id);
                }
            }
            reconcile(shared, inner);
            // Submitted under the state lock, so snapshots reach the saver in
            // the order the changes happened. The saver writes off-thread.
            shared.saver.submit(inner.data.clone());
            Ok((out, true))
        });
        shared.follow_sources();
        edited
    }

    /// Adds or replaces a widget. Its instances restart with the new
    /// manifest, folder and permissions (or show the block reason).
    pub fn upsert_widget(&self, id: &str, entry: WidgetEntry) {
        let shared = &self.shared;
        shared.update(|inner| {
            inner.widgets.insert(id.to_string(), Widget::from(entry));
            let ids: Vec<String> = inner
                .data
                .instances
                .iter()
                .filter(|i| i.widget == id)
                .map(|i| i.id.clone())
                .collect();
            for i in &ids {
                if inner.tasks.contains_key(i) {
                    inner.stop(i);
                }
            }
            reconcile(shared, inner);
        });
        shared.follow_sources();
    }

    /// Forgets a widget. Its instances stop and leave the strip but stay in
    /// the data, as for any widget that is not installed.
    pub fn remove_widget(&self, id: &str) {
        let shared = &self.shared;
        shared.update(|inner| {
            inner.widgets.remove(id);
            reconcile(shared, inner);
        });
        shared.follow_sources();
    }

    /// Hides or shows an instance (see `apply`).
    pub fn set_hidden(&self, instance_id: &str, hidden: bool) {
        let changed = self.edit(|data| {
            data.set_hidden(instance_id, hidden);
        });
        if changed {
            log::debug!("{instance_id} hidden: {hidden}; saving in the background");
        }
    }

    /// Waits up to `timeout` for pending `instances.json` writes, and tries
    /// once more when the last one failed. Returns whether everything reached
    /// the disk.
    pub fn flush_saves(&self, timeout: Duration) -> bool {
        let saver = &self.shared.saver;
        if saver.flush(timeout) {
            return true;
        }
        if !saver.failed() {
            return false;
        }
        {
            // Under the state lock, like every other snapshot.
            let inner = self.shared.lock();
            saver.submit(inner.data.clone());
        }
        saver.flush(timeout)
    }

    /// Writes `instances.json` again, also when nothing changed since the last
    /// write: the file may hold something that is no longer in the data. Waits
    /// and returns as `flush_saves` does.
    pub fn save_now(&self, timeout: Duration) -> bool {
        {
            // Under the state lock, like every other snapshot.
            let inner = self.shared.lock();
            self.shared.saver.submit(inner.data.clone());
        }
        self.flush_saves(timeout)
    }

    /// Stops all instance loops. A run already executing finishes on its own
    /// and its result is discarded. Waits briefly for a pending save, so a
    /// change made just before quitting is not lost.
    pub fn shutdown(self) {
        {
            let mut inner = self.shared.lock();
            let ids: Vec<String> = inner.tasks.keys().cloned().collect();
            for id in ids {
                inner.stop(&id);
            }
        }
        self.shared.follow_sources();
        if !self.flush_saves(SHUTDOWN_SAVE_WAIT) {
            log::warn!("instances.json was not saved");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::battery::fake::{device, FakeBattery};
    use crate::battery::Kind;
    use crate::display::{Block, Color, Frame, TextSize};
    use crate::instances::{Group, Instance};
    use crate::load::fake::FakeLoad;
    use crate::load::Reading;
    use crate::logbook::LogLevel;
    use crate::manifest::Permissions;
    use crate::media::fake::{session, FakeMedia};
    use crate::sandbox::{HttpFuture, HttpRequest};
    use crate::secrets::SecretStore;
    use crate::strip::model::{Member, SlotKind, SlotState};
    use serde_json::{json, Map};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct NoHttp;
    impl HttpClient for NoHttp {
        fn send(&self, _req: HttpRequest) -> HttpFuture<'_> {
            Box::pin(std::future::pending())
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
                "id": "w", "name": "W", "formatVersion": 1, "refresh": 60,
                "settings": [{"key": "apiKey", "label": "API key", "kind": "secret"}]
            }))
            .unwrap(),
        )
    }

    fn inst(n: u32, hidden: bool) -> Instance {
        Instance {
            id: id(n),
            widget: "w".into(),
            settings: Map::new(),
            hidden,
            max_width: None,
        }
    }

    fn id(n: u32) -> String {
        format!("inst-{n:08x}")
    }

    fn entry(dir: &str) -> WidgetEntry {
        WidgetEntry::bundled(manifest(), PathBuf::from(dir))
    }

    fn widgets() -> HashMap<String, WidgetEntry> {
        HashMap::from([("w".to_string(), entry("wdir"))])
    }

    type Published = Arc<Mutex<Vec<StripModel>>>;

    struct Rig {
        handle: SchedulerHandle,
        published: Published,
        written: Arc<Mutex<Vec<Instances>>>,
        path: PathBuf,
        secrets: SecretStore,
        media: Arc<FakeMedia>,
        battery: Arc<FakeBattery>,
        load: Arc<FakeLoad>,
        _dir: tempfile::TempDir,
    }

    impl Rig {
        fn start(
            data: Instances,
            f: impl Fn(&str) -> Result<Output, RunError> + Send + Sync + 'static,
        ) -> Rig {
            Self::start_ctx(data, move |ctx| {
                let r = f(&ctx.instance_id);
                Box::pin(async move { r })
            })
        }

        /// Like `start`, but the runner sees the whole `RunContext`.
        fn start_ctx(
            data: Instances,
            f: impl Fn(RunContext) -> RunFuture + Send + Sync + 'static,
        ) -> Rig {
            Self::start_full(widgets(), data, Arc::new(f))
        }

        fn start_full(
            widgets: HashMap<String, WidgetEntry>,
            data: Instances,
            runner: Runner,
        ) -> Rig {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("instances.json");
            let written: Arc<Mutex<Vec<Instances>>> = Arc::default();
            let w = written.clone();
            let writer: Writer = Arc::new(move |p: &Path, d: &Instances| {
                w.lock().unwrap().push(d.clone());
                instances::save(p, d)
            });
            let published: Published = Arc::default();
            let sink = published.clone();
            let secrets = test_store(&dir);
            let media: Arc<FakeMedia> = Arc::default();
            let battery: Arc<FakeBattery> = Arc::default();
            let load: Arc<FakeLoad> = Arc::default();
            let sources = Sources {
                media: media.clone(),
                battery: battery.clone(),
                load: load.clone(),
            };
            let handle = Scheduler::start_with_writer(
                widgets,
                data,
                Arc::new(NoHttp),
                sources,
                secrets.clone(),
                runner,
                path.clone(),
                writer,
                move |m| sink.lock().unwrap().push(m),
            );
            Rig {
                handle,
                published,
                written,
                path,
                secrets,
                media,
                battery,
                load,
                _dir: dir,
            }
        }

        fn last(&self) -> StripModel {
            self.published.lock().unwrap().last().cloned().unwrap()
        }

        fn count(&self) -> usize {
            self.published.lock().unwrap().len()
        }
    }

    fn test_store(dir: &tempfile::TempDir) -> SecretStore {
        SecretStore::new(dir.path().join("secrets"))
    }

    async fn advance(secs: u64) {
        tokio::time::sleep(Duration::from_secs(secs)).await;
    }

    fn single_state(m: &StripModel, i: usize) -> SlotState {
        match &m.slots[i].kind {
            SlotKind::Single { state, .. } => state.clone(),
            other => panic!("not single: {other:?}"),
        }
    }

    fn data(instances: Vec<Instance>) -> Instances {
        let order = instances.iter().map(|i| i.id.clone()).collect();
        Instances {
            instances,
            groups: vec![],
            order,
        }
    }

    #[test]
    fn backoff_doubles_and_caps() {
        for offline in [false, true] {
            let secs = |refresh, failures| next_delay(refresh, failures, offline).as_secs();
            assert_eq!(secs(60, 0), 60);
            assert_eq!(secs(60, 1), 120);
            assert_eq!(secs(60, 3), 480);
            assert_eq!(secs(60, 4), 600);
            assert_eq!(secs(10, 10), 600);
            assert_eq!(secs(10, 1000), 600);
            assert_eq!(secs(600, 1), 600);
            assert_eq!(secs(3600, 0), 3600);
        }
    }

    #[test]
    fn a_failed_run_never_comes_back_sooner_than_refresh_unless_offline() {
        for failures in [1, 2, 1000] {
            assert_eq!(next_delay(3600, failures, false).as_secs(), 3600);
            assert_eq!(next_delay(601, failures, false).as_secs(), 601);
            assert_eq!(next_delay(3600, failures, true).as_secs(), 600);
        }
    }

    /// How often a widget with a refresh of an hour runs in the first
    /// `secs` seconds when every run fails with `error`.
    async fn hourly_runs(secs: u64, error: fn() -> RunError) -> usize {
        let hourly = serde_json::from_value(json!({
            "id": "w", "name": "W", "formatVersion": 1, "refresh": 3600
        }))
        .unwrap();
        let widget = WidgetEntry::bundled(Arc::new(hourly), PathBuf::from("wdir"));
        let runs = Arc::new(AtomicUsize::new(0));
        let count = runs.clone();
        let _rig = Rig::start_full(
            HashMap::from([("w".to_string(), widget)]),
            data(vec![inst(1, false)]),
            Arc::new(move |_| {
                count.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move { Err(error()) })
            }),
        );
        advance(secs).await;
        runs.load(Ordering::SeqCst)
    }

    #[tokio::test(start_paused = true)]
    async fn an_offline_run_is_tried_again_within_ten_minutes() {
        let offline = || RunError::Offline(Box::new(RunError::Script("no price".into())));
        assert_eq!(hourly_runs(610, offline).await, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_run_waits_for_the_normal_refresh() {
        let refused = || RunError::Script("Open-Meteo answered 429".into());
        assert_eq!(hourly_runs(3590, refused).await, 1);
        assert_eq!(hourly_runs(3610, refused).await, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn failure_keeps_last_output_stale() {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let rig = Rig::start(data(vec![inst(1, false)]), move |_| {
            match c.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(out("one")),
                1 => Err(RunError::Timeout),
                _ => Ok(out("two")),
            }
        });
        assert_eq!(single_state(&rig.last(), 0), SlotState::Loading);
        advance(3).await;
        assert_eq!(single_state(&rig.last(), 0), SlotState::Ok(out("one")));
        advance(60).await;
        // Failure with a previous good output: Stale(previous), not Error.
        assert_eq!(single_state(&rig.last(), 0), SlotState::Stale(out("one")));
        // One failure doubles the wait: nothing yet after 60 more seconds.
        advance(60).await;
        assert_eq!(single_state(&rig.last(), 0), SlotState::Stale(out("one")));
        advance(61).await;
        assert_eq!(single_state(&rig.last(), 0), SlotState::Ok(out("two")));
    }

    #[tokio::test(start_paused = true)]
    async fn first_failure_without_output_is_error() {
        let rig = Rig::start(data(vec![inst(1, false)]), |_| Err(RunError::Timeout));
        advance(3).await;
        assert!(matches!(
            single_state(&rig.last(), 0),
            SlotState::Error { last: None, .. }
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn one_failure_does_not_stop_others() {
        let b_runs = Arc::new(AtomicUsize::new(0));
        let b = b_runs.clone();
        let (a_id, b_id) = (id(1), id(2));
        let rig = Rig::start(data(vec![inst(1, false), inst(2, false)]), move |who| {
            if who == a_id {
                Err(RunError::Script("boom".into()))
            } else {
                assert_eq!(who, b_id);
                Ok(out(&b.fetch_add(1, Ordering::SeqCst).to_string()))
            }
        });
        advance(3).await;
        for n in 0..3 {
            let m = rig.last();
            assert!(matches!(
                single_state(&m, 0),
                SlotState::Error { last: None, .. }
            ));
            assert_eq!(single_state(&m, 1), SlotState::Ok(out(&n.to_string())));
            advance(60).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn hidden_instances_not_published_and_not_run() {
        let hidden_runs = Arc::new(AtomicUsize::new(0));
        let h = hidden_runs.clone();
        let hid = id(2);
        let rig = Rig::start(data(vec![inst(1, false), inst(2, true)]), move |who| {
            if who == hid {
                h.fetch_add(1, Ordering::SeqCst);
            }
            Ok(out("x"))
        });
        advance(130).await;
        assert_eq!(hidden_runs.load(Ordering::SeqCst), 0);
        assert_eq!(rig.last().slots.len(), 1);
        assert_eq!(rig.last().slots[0].id, id(1));

        rig.handle.set_hidden(&id(2), false);
        assert_eq!(rig.last().slots.len(), 2);
        assert_eq!(single_state(&rig.last(), 1), SlotState::Loading);
        advance(3).await;
        assert_eq!(single_state(&rig.last(), 1), SlotState::Ok(out("x")));
        assert_eq!(hidden_runs.load(Ordering::SeqCst), 1);

        rig.handle.set_hidden(&id(1), true);
        assert_eq!(rig.last().slots.len(), 1);
        assert!(rig.handle.flush_saves(Duration::from_secs(5)));
        let saved = crate::instances::load(&rig.path);
        assert!(
            saved
                .instances
                .iter()
                .find(|i| i.id == id(1))
                .unwrap()
                .hidden
        );
        assert!(
            !saved
                .instances
                .iter()
                .find(|i| i.id == id(2))
                .unwrap()
                .hidden
        );
    }

    #[tokio::test(start_paused = true)]
    async fn unknown_widget_instance_is_not_shown_or_run_but_is_saved() {
        let runs = Arc::new(Mutex::new(Vec::<String>::new()));
        let r = runs.clone();
        let mut orphan = inst(2, false);
        orphan.widget = "gone".into();
        let rig = Rig::start(data(vec![inst(1, false), orphan]), move |who| {
            r.lock().unwrap().push(who.to_string());
            Ok(out("x"))
        });
        advance(3).await;
        assert_eq!(rig.last().slots.len(), 1);
        assert_eq!(rig.last().slots[0].id, id(1));
        assert!(runs.lock().unwrap().iter().all(|w| *w == id(1)));
        rig.handle.set_hidden(&id(1), true);
        assert!(rig.handle.flush_saves(Duration::from_secs(5)));
        let saved = crate::instances::load(&rig.path);
        assert!(saved
            .instances
            .iter()
            .any(|i| i.id == id(2) && i.widget == "gone"));
    }

    #[test]
    fn showing_an_instance_from_a_plain_thread_does_not_panic() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let published: Published = Arc::default();
        let sink = published.clone();
        let handle = rt.block_on(async {
            Scheduler::start_with_runner(
                widgets(),
                data(vec![inst(1, true)]),
                Arc::new(NoHttp),
                Sources::none(),
                test_store(&dir),
                Arc::new(|_| Box::pin(async { Ok(out("x")) })),
                dir.path().join("i.json"),
                move |m| sink.lock().unwrap().push(m),
            )
        });
        // No runtime context on this thread, like the strip thread.
        let handle = std::thread::spawn(move || {
            handle.set_hidden(&id(1), false);
            handle
        })
        .join()
        .expect("set_hidden panicked off the runtime");
        let last = published.lock().unwrap().last().cloned().unwrap();
        assert_eq!(last.slots.len(), 1);
        handle.shutdown();
        rt.shutdown_background();
    }

    #[test]
    fn a_flush_tells_whether_the_last_write_worked() {
        for thread in [true, false] {
            let broken = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let b = broken.clone();
            let writer: Writer = Arc::new(move |_: &Path, _: &Instances| {
                if b.load(Ordering::SeqCst) {
                    return Err(std::io::Error::other("disk full"));
                }
                Ok(())
            });
            let saver = Saver::start_with(PathBuf::from("x"), writer, |job| {
                if !thread {
                    return Err(std::io::Error::other("no threads"));
                }
                std::thread::Builder::new().spawn(job).map(|_| ())
            });
            assert!(saver.flush(Duration::from_secs(5)));
            saver.submit(data(vec![inst(1, true)]));
            assert!(!saver.flush(Duration::from_secs(5)));
            broken.store(false, Ordering::SeqCst);
            saver.submit(data(vec![inst(1, true)]));
            assert!(saver.flush(Duration::from_secs(5)));
        }
    }

    #[test]
    fn saver_writes_synchronously_when_its_thread_cannot_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instances.json");
        let writes = Arc::new(AtomicUsize::new(0));
        let w = writes.clone();
        let writer: Writer = Arc::new(move |p: &Path, d: &Instances| {
            w.fetch_add(1, Ordering::SeqCst);
            instances::save(p, d)
        });
        let saver = Saver::start_with(path.clone(), writer, |_job| {
            Err(std::io::Error::other("no threads"))
        });
        saver.submit(data(vec![inst(1, true)]));
        assert_eq!(writes.load(Ordering::SeqCst), 1);
        assert!(instances::load(&path).instances[0].hidden);
        saver.submit(data(vec![inst(1, false)]));
        assert!(!instances::load(&path).instances[0].hidden);
        // Nothing is pending, so a flush (and shutdown) returns at once.
        let t0 = std::time::Instant::now();
        assert!(saver.flush(Duration::from_secs(5)));
        assert!(t0.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn set_hidden_does_not_wait_for_disk_and_the_last_call_wins() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instances.json");
        // A writer that blocks until the test opens the gate.
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let writes = Arc::new(AtomicUsize::new(0));
        let (g, w) = (gate.clone(), writes.clone());
        let writer: Writer = Arc::new(move |p: &Path, d: &Instances| {
            let (lock, cv) = &*g;
            let mut open = lock.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            w.fetch_add(1, Ordering::SeqCst);
            instances::save(p, d)
        });
        let published: Published = Arc::default();
        let sink = published.clone();
        let handle = rt.block_on(async {
            Scheduler::start_with_writer(
                widgets(),
                data(vec![inst(1, false), inst(2, false)]),
                Arc::new(NoHttp),
                Sources::none(),
                test_store(&dir),
                Arc::new(|_| Box::pin(std::future::pending())),
                path.clone(),
                writer,
                move |m| sink.lock().unwrap().push(m),
            )
        });

        // Showing an instance spawns its loop, which needs the runtime.
        let _rt = rt.enter();
        // The writer is stuck, yet every call returns and publishes at once.
        let t0 = std::time::Instant::now();
        handle.set_hidden(&id(1), true);
        handle.set_hidden(&id(2), true);
        handle.set_hidden(&id(1), false);
        assert!(t0.elapsed() < Duration::from_secs(1));
        let last = published.lock().unwrap().last().cloned().unwrap();
        assert_eq!(last.slots.len(), 1);
        assert_eq!(last.slots[0].id, id(1));
        assert!(!path.exists());

        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        assert!(handle.flush_saves(Duration::from_secs(5)));
        let saved = instances::load(&path);
        let hidden = |n: u32| {
            saved
                .instances
                .iter()
                .find(|i| i.id == id(n))
                .unwrap()
                .hidden
        };
        assert!(!hidden(1));
        assert!(hidden(2));
        // Three changes, coalesced into at most two writes.
        assert!(writes.load(Ordering::SeqCst) <= 2);
        handle.shutdown();
        rt.shutdown_background();
    }

    type Actions = Arc<Mutex<Vec<Option<String>>>>;

    /// One instance whose runs take `secs`, and the action of each run.
    fn clickable(secs: u64) -> (Rig, Actions) {
        let actions: Actions = Arc::default();
        let seen = actions.clone();
        let rig = Rig::start_ctx(data(vec![inst(1, false)]), move |ctx| {
            seen.lock().unwrap().push(ctx.action);
            Box::pin(async move {
                advance(secs).await;
                Ok(out("x"))
            })
        });
        (rig, actions)
    }

    /// The actions so far, "-" for a run without one.
    fn seen(actions: &Actions) -> Vec<String> {
        let actions = actions.lock().unwrap();
        let name = |a: &Option<String>| a.clone().unwrap_or("-".into());
        actions.iter().map(name).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_click_runs_at_once_with_its_action() {
        let (rig, actions) = clickable(0);
        advance(3).await;
        rig.handle.click(&id(1), "next");
        advance(1).await;
        assert_eq!(seen(&actions), ["-", "next"]);
        // It counts as a refresh: the next one is a whole period later.
        advance(58).await;
        assert_eq!(seen(&actions).len(), 2);
        advance(2).await;
        assert_eq!(seen(&actions), ["-", "next", "-"]);
    }

    #[tokio::test(start_paused = true)]
    async fn every_click_is_one_run_in_order() {
        let (rig, actions) = clickable(5);
        advance(3).await;
        for action in ["a", "b", "a"] {
            rig.handle.click(&id(1), action);
        }
        assert_eq!(seen(&actions), ["-"]);
        advance(70).await;
        assert_eq!(seen(&actions), ["-", "a", "b", "a"]);
        advance(12).await;
        assert_eq!(seen(&actions), ["-", "a", "b", "a", "-"]);
    }

    #[tokio::test(start_paused = true)]
    async fn at_most_five_clicks_wait() {
        let (rig, actions) = clickable(5);
        advance(3).await;
        for action in ["1", "2", "3", "4", "5", "6", "7"] {
            rig.handle.click(&id(1), action);
        }
        advance(45).await;
        assert_eq!(seen(&actions), ["-", "1", "2", "3", "4", "5"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_click_just_before_a_normal_run_gives_no_extra_run() {
        let (rig, actions) = clickable(0);
        advance(3).await;
        let guard = rig.handle.shared.lock().guards[&id(1)].clone();
        let held = guard.lock_owned().await;
        // The refresh is due and waits for the guard, so the click that comes
        // now leaves a permit behind.
        advance(62).await;
        rig.handle.click(&id(1), "next");
        advance(1).await;
        assert_eq!(seen(&actions), ["-"]);
        drop(held);
        advance(55).await;
        assert_eq!(seen(&actions), ["-", "next"]);
        advance(6).await;
        assert_eq!(seen(&actions), ["-", "next", "-"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refresh_asked_for_before_a_click_gives_no_run_of_its_own() {
        let (rig, actions) = clickable(5);
        advance(3).await;
        rig.handle.refresh_now(&id(1));
        rig.handle.click(&id(1), "next");
        advance(50).await;
        assert_eq!(seen(&actions), ["-", "next"]);
        // One that is asked for during the run of the click still counts.
        rig.handle.click(&id(1), "next");
        advance(1).await;
        rig.handle.refresh_now(&id(1));
        advance(20).await;
        assert_eq!(seen(&actions), ["-", "next", "next", "-"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_click_runs_during_the_wait_after_a_failure() {
        let actions: Actions = Arc::default();
        let sink = actions.clone();
        let rig = Rig::start_ctx(data(vec![inst(1, false)]), move |ctx| {
            let mut runs = sink.lock().unwrap();
            runs.push(ctx.action);
            let result = match runs.len() {
                2 => Err(RunError::Timeout),
                n => Ok(out(&n.to_string())),
            };
            Box::pin(async move { result })
        });
        advance(63).await;
        assert_eq!(single_state(&rig.last(), 0), SlotState::Stale(out("1")));
        rig.handle.click(&id(1), "next");
        advance(1).await;
        assert_eq!(seen(&actions), ["-", "-", "next"]);
        assert_eq!(single_state(&rig.last(), 0), SlotState::Ok(out("3")));
    }

    #[tokio::test(start_paused = true)]
    async fn hiding_forgets_waiting_clicks() {
        let (rig, actions) = clickable(5);
        advance(3).await;
        rig.handle.click(&id(1), "next");
        rig.handle.set_hidden(&id(1), true);
        rig.handle.set_hidden(&id(1), false);
        advance(30).await;
        assert_eq!(seen(&actions), ["-", "-"]);
    }

    #[tokio::test(start_paused = true)]
    async fn clicks_on_blocked_and_unknown_instances_are_ignored() {
        let actions: Actions = Arc::default();
        let sink = actions.clone();
        let blocked = WidgetEntry {
            blocked: Some("Not allowed".into()),
            ..entry("wdir")
        };
        let mut hidden = inst(2, true);
        hidden.widget = "v".into();
        let rig = Rig::start_full(
            HashMap::from([("w".to_string(), blocked), ("v".to_string(), entry("v"))]),
            data(vec![inst(1, false), hidden]),
            Arc::new(move |ctx| {
                sink.lock().unwrap().push(ctx.action);
                Box::pin(async { Ok(out("x")) })
            }),
        );
        for instance in [id(1), id(2), id(3)] {
            rig.handle.click(&instance, "next");
        }
        advance(130).await;
        assert!(seen(&actions).is_empty());
        rig.handle.set_hidden(&id(2), false);
        advance(3).await;
        assert_eq!(seen(&actions), ["-"]);
    }

    #[tokio::test(start_paused = true)]
    async fn group_members_published_in_group_slot() {
        let d = Instances {
            instances: vec![inst(1, false), inst(2, false), inst(3, false)],
            groups: vec![Group {
                id: "grp-00000001".into(),
                members: vec![id(1), id(2)],
                interval: 8,
            }],
            order: vec![id(3), "grp-00000001".into()],
        };
        let rig = Rig::start(d, |who| Ok(out(who)));
        advance(3).await;
        let m = rig.last();
        assert_eq!(m.slots.len(), 2);
        assert_eq!(m.slots[0].id, id(3));
        assert_eq!(m.slots[1].id, "grp-00000001");
        match &m.slots[1].kind {
            SlotKind::Group { interval, members } => {
                assert_eq!(*interval, 8);
                let got: Vec<&Member> = members.iter().collect();
                assert_eq!(got.len(), 2);
                assert_eq!(got[0].instance_id, id(1));
                assert_eq!(got[0].state, SlotState::Ok(out(&id(1))));
                assert_eq!(*got[0].widget_dir, PathBuf::from("wdir"));
                assert_eq!(got[1].instance_id, id(2));
                assert_eq!(got[1].state, SlotState::Ok(out(&id(2))));
            }
            other => panic!("not a group: {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn publish_only_on_change() {
        let runs = Arc::new(AtomicUsize::new(0));
        let r = runs.clone();
        let rig = Rig::start(data(vec![inst(1, false)]), move |_| {
            r.fetch_add(1, Ordering::SeqCst);
            Ok(out("same"))
        });
        advance(200).await;
        assert!(runs.load(Ordering::SeqCst) >= 3);
        // Initial Loading model, then one change to Ok; repeats are silent.
        assert_eq!(rig.count(), 2);
        assert_eq!(rig.last().generation, 2);
    }

    fn bar(per_second: f64) -> Output {
        let mut o = out("bar");
        o.frames[0].blocks.push(Block::Bar {
            value: 0.2,
            color: Color::Default,
            width: None,
            per_second,
        });
        o
    }

    #[tokio::test(start_paused = true)]
    async fn the_same_moving_output_is_published_again() {
        let rig = Rig::start(data(vec![inst(1, false)]), |_| Ok(bar(0.01)));
        advance(3).await;
        let first = rig.last().ran_at[&id(1)];
        advance(60).await;
        // Loading, then one model for each run.
        assert_eq!(rig.count(), 3);
        assert_eq!(rig.last().generation, 3);
        let second = rig.last().ran_at[&id(1)];
        assert_eq!((second - first).as_secs(), 60);

        let still = Rig::start(data(vec![inst(1, false)]), |_| Ok(bar(0.0)));
        advance(63).await;
        assert_eq!(still.count(), 2);
        assert!(still.last().ran_at.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_run_keeps_ran_at() {
        let calls = Arc::new(AtomicUsize::new(0));
        let rig = Rig::start(data(vec![inst(1, false)]), move |_| {
            match calls.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(bar(0.01)),
                1 => Err(RunError::Timeout),
                _ => Ok(bar(0.0)),
            }
        });
        advance(3).await;
        let first = rig.last().ran_at;
        assert_eq!(first.len(), 1);
        advance(60).await;
        assert_eq!(single_state(&rig.last(), 0), SlotState::Stale(bar(0.01)));
        assert_eq!(rig.last().ran_at, first);
        // A good run without a moving bar forgets it.
        advance(121).await;
        assert_eq!(single_state(&rig.last(), 0), SlotState::Ok(bar(0.0)));
        assert!(rig.last().ran_at.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_hidden_instance_forgets_ran_at() {
        let rig = Rig::start(data(vec![inst(1, false)]), |_| Ok(bar(0.01)));
        advance(3).await;
        assert_eq!(rig.last().ran_at.len(), 1);
        rig.handle.set_hidden(&id(1), true);
        assert!(rig.last().ran_at.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn refresh_now_runs_without_waiting() {
        let runs = Arc::new(AtomicUsize::new(0));
        let r = runs.clone();
        let rig = Rig::start(data(vec![inst(1, false)]), move |_| {
            Ok(out(&r.fetch_add(1, Ordering::SeqCst).to_string()))
        });
        advance(3).await;
        assert_eq!(single_state(&rig.last(), 0), SlotState::Ok(out("0")));
        rig.handle.refresh_now(&id(1));
        advance(1).await;
        assert_eq!(single_state(&rig.last(), 0), SlotState::Ok(out("1")));
    }

    #[tokio::test(start_paused = true)]
    async fn runs_of_one_instance_never_overlap() {
        let active = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        let (a, mx) = (active.clone(), max_seen.clone());
        let dir = tempfile::tempdir().unwrap();
        let widgets = widgets();
        let runner: Runner = Arc::new(move |_ctx| {
            let (a, mx) = (a.clone(), mx.clone());
            Box::pin(async move {
                let now = a.fetch_add(1, Ordering::SeqCst) + 1;
                mx.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(5)).await;
                a.fetch_sub(1, Ordering::SeqCst);
                Ok(out("x"))
            })
        });
        let handle = Scheduler::start_with_runner(
            widgets,
            data(vec![inst(1, false)]),
            Arc::new(NoHttp),
            Sources::none(),
            test_store(&dir),
            runner,
            dir.path().join("i.json"),
            |_| {},
        );
        advance(3).await; // a run is in flight
        for _ in 0..5 {
            handle.refresh_now(&id(1));
        }
        advance(60).await;
        assert_eq!(max_seen.load(Ordering::SeqCst), 1);
    }

    /// Tracks how many runs execute at once, per instance and overall.
    #[derive(Default)]
    struct Concurrency {
        per_instance: Mutex<HashMap<String, usize>>,
        active: AtomicUsize,
        max_total: AtomicUsize,
        max_per_instance: AtomicUsize,
        runs: AtomicUsize,
    }

    fn slow_runner(c: Arc<Concurrency>) -> Runner {
        Arc::new(move |ctx: RunContext| {
            let c = c.clone();
            Box::pin(async move {
                c.runs.fetch_add(1, Ordering::SeqCst);
                let total = c.active.fetch_add(1, Ordering::SeqCst) + 1;
                c.max_total.fetch_max(total, Ordering::SeqCst);
                let mine = {
                    let mut m = c.per_instance.lock().unwrap();
                    let n = m.entry(ctx.instance_id.clone()).or_default();
                    *n += 1;
                    *n
                };
                c.max_per_instance.fetch_max(mine, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(5)).await;
                *c.per_instance
                    .lock()
                    .unwrap()
                    .get_mut(&ctx.instance_id)
                    .unwrap() -= 1;
                c.active.fetch_sub(1, Ordering::SeqCst);
                Ok(out("x"))
            })
        })
    }

    fn start_slow(count: u32, c: Arc<Concurrency>) -> (SchedulerHandle, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let widgets = widgets();
        let handle = Scheduler::start_with_runner(
            widgets,
            data((1..=count).map(|n| inst(n, false)).collect()),
            Arc::new(NoHttp),
            Sources::none(),
            test_store(&dir),
            slow_runner(c),
            dir.path().join("i.json"),
            |_| {},
        );
        (handle, dir)
    }

    #[tokio::test(start_paused = true)]
    async fn hide_then_show_mid_run_does_not_overlap() {
        let c = Arc::new(Concurrency::default());
        let (handle, _dir) = start_slow(1, c.clone());
        advance(3).await; // the first run is in flight
        assert_eq!(c.active.load(Ordering::SeqCst), 1);
        handle.set_hidden(&id(1), true);
        handle.set_hidden(&id(1), false);
        advance(120).await;
        assert_eq!(c.max_per_instance.load(Ordering::SeqCst), 1);
        // The restarted loop did run again after the first run ended.
        assert!(c.runs.load(Ordering::SeqCst) >= 2);
    }

    #[tokio::test(start_paused = true)]
    async fn global_run_cap_holds_across_hide_show_toggles() {
        let c = Arc::new(Concurrency::default());
        let (handle, _dir) = start_slow(10, c.clone());
        for round in 0..4 {
            advance(3).await;
            for n in 1..=10 {
                handle.set_hidden(&id(n), true);
                handle.set_hidden(&id(n), false);
            }
            advance(round + 1).await;
        }
        advance(120).await;
        assert_eq!(c.max_per_instance.load(Ordering::SeqCst), 1);
        assert_eq!(c.max_total.load(Ordering::SeqCst), MAX_CONCURRENT_RUNS);
    }

    type Calls = Arc<Mutex<HashMap<String, usize>>>;

    /// A runner body that counts calls per instance id and outputs the id.
    fn counting(calls: Calls) -> impl Fn(&str) -> Result<Output, RunError> + Send + Sync {
        move |who: &str| {
            *calls.lock().unwrap().entry(who.to_string()).or_default() += 1;
            Ok(out(who))
        }
    }

    fn calls_of(calls: &Calls, n: u32) -> usize {
        calls.lock().unwrap().get(&id(n)).copied().unwrap_or(0)
    }

    #[tokio::test(start_paused = true)]
    async fn apply_starts_added_instance() {
        let calls: Calls = Arc::default();
        let rig = Rig::start(data(vec![inst(1, false)]), counting(calls.clone()));
        advance(3).await;
        let mut next = rig.handle.snapshot();
        next.instances.push(inst(2, false));
        rig.handle.apply(next);
        let m = rig.last();
        assert_eq!(m.slots.len(), 2);
        assert_eq!(m.slots[1].id, id(2));
        assert_eq!(single_state(&m, 1), SlotState::Loading);
        advance(3).await;
        assert_eq!(calls_of(&calls, 2), 1);
        assert_eq!(single_state(&rig.last(), 1), SlotState::Ok(out(&id(2))));
    }

    #[tokio::test(start_paused = true)]
    async fn apply_stops_removed_instance() {
        let calls: Calls = Arc::default();
        let rig = Rig::start(
            data(vec![inst(1, false), inst(2, false)]),
            counting(calls.clone()),
        );
        advance(3).await;
        assert_eq!(calls_of(&calls, 2), 1);
        let mut next = rig.handle.snapshot();
        next.instances.retain(|i| i.id != id(2));
        next.order.retain(|o| *o != id(2));
        rig.handle.apply(next);
        assert_eq!(rig.last().slots.len(), 1);
        assert!(!rig.handle.statuses().contains_key(&id(2)));
        advance(600).await;
        assert_eq!(calls_of(&calls, 2), 1);
        assert!(calls_of(&calls, 1) > 1);
        assert!(rig
            .handle
            .snapshot()
            .instances
            .iter()
            .all(|i| i.id != id(2)));
    }

    #[tokio::test(start_paused = true)]
    async fn apply_restarts_changed_instance_and_drops_stale_result() {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let (g, sn, a, mx) = (
            gate.clone(),
            seen.clone(),
            active.clone(),
            max_active.clone(),
        );
        let mut first = inst(1, false);
        first.settings.insert("coin".into(), json!("BTC"));
        let rig = Rig::start_ctx(data(vec![first]), move |ctx| {
            let coin = ctx.settings["coin"].as_str().unwrap().to_string();
            let call = {
                let mut s = sn.lock().unwrap();
                s.push(coin.clone());
                s.len()
            };
            let (g, a, mx) = (g.clone(), a.clone(), mx.clone());
            Box::pin(async move {
                let now = a.fetch_add(1, Ordering::SeqCst) + 1;
                mx.fetch_max(now, Ordering::SeqCst);
                if call == 1 {
                    g.acquire().await.unwrap().forget();
                }
                a.fetch_sub(1, Ordering::SeqCst);
                Ok(out(&coin))
            })
        });
        advance(3).await; // run #1 is blocked on the gate
        assert_eq!(active.load(Ordering::SeqCst), 1);
        let mut next = rig.handle.snapshot();
        next.instances[0]
            .settings
            .insert("coin".into(), json!("ETH"));
        rig.handle.apply(next);
        advance(3).await; // the restarted loop waits for run #1
        assert_eq!(seen.lock().unwrap().len(), 1);
        gate.add_permits(1);
        advance(3).await;
        assert_eq!(single_state(&rig.last(), 0), SlotState::Ok(out("ETH")));
        let all = rig.published.lock().unwrap().clone();
        assert!(all
            .iter()
            .all(|m| single_state(m, 0) != SlotState::Ok(out("BTC"))));
        assert_eq!(*seen.lock().unwrap(), vec!["BTC", "ETH"]);
        assert_eq!(max_active.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn apply_reorder_and_group_only_republishes() {
        let calls: Calls = Arc::default();
        let rig = Rig::start(
            data(vec![inst(1, false), inst(2, false)]),
            counting(calls.clone()),
        );
        advance(3).await;
        let before = (calls_of(&calls, 1), calls_of(&calls, 2));

        let mut next = rig.handle.snapshot();
        next.order.reverse();
        next.instances[0].max_width = Some(80);
        rig.handle.apply(next);
        let m = rig.last();
        assert_eq!(m.slots[0].id, id(2));
        assert_eq!(m.slots[1].id, id(1));
        assert_eq!(single_state(&m, 0), SlotState::Ok(out(&id(2))));
        match &m.slots[1].kind {
            SlotKind::Single { max_width, .. } => assert_eq!(*max_width, Some(80)),
            other => panic!("not single: {other:?}"),
        }

        let mut next = rig.handle.snapshot();
        next.groups = vec![Group {
            id: "grp-00000001".into(),
            members: vec![id(1), id(2)],
            interval: 8,
        }];
        next.order = vec!["grp-00000001".into()];
        rig.handle.apply(next);
        let m = rig.last();
        assert_eq!(m.slots.len(), 1);
        match &m.slots[0].kind {
            SlotKind::Group { members, .. } => {
                assert_eq!(members.len(), 2);
                assert!(members
                    .iter()
                    .all(|mb| mb.state == SlotState::Ok(out(&mb.instance_id))));
            }
            other => panic!("not a group: {other:?}"),
        }
        advance(3).await;
        assert_eq!((calls_of(&calls, 1), calls_of(&calls, 2)), before);
    }

    #[tokio::test(start_paused = true)]
    async fn apply_saves_in_background() {
        let rig = Rig::start(data(vec![inst(1, false)]), |_| Ok(out("x")));
        let mut next = rig.handle.snapshot();
        next.instances.push(inst(2, true));
        next.instances[0]
            .settings
            .insert("coin".into(), json!("ETH"));
        rig.handle.apply(next);
        assert!(rig.handle.flush_saves(Duration::from_secs(5)));
        let last = rig.written.lock().unwrap().last().cloned().unwrap();
        assert_eq!(last, rig.handle.snapshot());
        assert_eq!(last.instances.len(), 2);
        assert_eq!(last.instances[0].settings["coin"], json!("ETH"));
        // The normalised data is saved: the new instance joined the order.
        assert_eq!(last.order, vec![id(1), id(2)]);
        assert_eq!(crate::instances::load(&rig.path), last);
    }

    #[tokio::test(start_paused = true)]
    async fn blocked_widget_shows_reason_and_does_not_run() {
        let calls: Calls = Arc::default();
        let rig = Rig::start(data(vec![inst(1, false)]), counting(calls.clone()));
        advance(3).await;
        assert_eq!(calls_of(&calls, 1), 1);
        let mut blocked = entry("wdir");
        blocked.blocked = Some("Waiting for permission review".into());
        rig.handle.upsert_widget("w", blocked);
        let want = SlotState::Error {
            message: "Waiting for permission review".into(),
            last: None,
        };
        assert_eq!(single_state(&rig.last(), 0), want);
        assert_eq!(rig.handle.statuses()[&id(1)], want);
        advance(600).await;
        assert_eq!(calls_of(&calls, 1), 1);
        assert_eq!(single_state(&rig.last(), 0), want);

        // Added while blocked: still not run, still the reason.
        let mut next = rig.handle.snapshot();
        next.instances.push(inst(2, false));
        rig.handle.apply(next);
        advance(600).await;
        assert_eq!(calls_of(&calls, 2), 0);
        assert_eq!(rig.handle.statuses()[&id(2)], want);
    }

    #[tokio::test(start_paused = true)]
    async fn upsert_widget_restarts_its_instances() {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let rig = Rig::start_ctx(data(vec![inst(1, false)]), move |ctx| {
            c.fetch_add(1, Ordering::SeqCst);
            let dir = ctx.widget_dir.display().to_string();
            Box::pin(async move { Ok(out(&dir)) })
        });
        advance(3).await;
        assert_eq!(single_state(&rig.last(), 0), SlotState::Ok(out("wdir")));
        rig.handle.upsert_widget("w", entry("wdir2"));
        let m = rig.last();
        assert_eq!(single_state(&m, 0), SlotState::Loading);
        match &m.slots[0].kind {
            SlotKind::Single { widget_dir, .. } => {
                assert_eq!(**widget_dir, PathBuf::from("wdir2"))
            }
            other => panic!("not single: {other:?}"),
        }
        advance(3).await;
        assert_eq!(single_state(&rig.last(), 0), SlotState::Ok(out("wdir2")));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn remove_widget_stops_its_instances_and_keeps_them() {
        let calls: Calls = Arc::default();
        let rig = Rig::start(data(vec![inst(1, false)]), counting(calls.clone()));
        advance(3).await;
        rig.handle.remove_widget("w");
        assert!(rig.last().slots.is_empty());
        assert!(rig.handle.statuses().is_empty());
        advance(600).await;
        assert_eq!(calls_of(&calls, 1), 1);
        assert_eq!(rig.handle.snapshot().instances.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn run_uses_approved_permissions() {
        let declared: Manifest = serde_json::from_value(json!({
            "id": "w", "name": "W", "formatVersion": 1, "refresh": 60,
            "permissions": {"network": ["declared.example.com"]}
        }))
        .unwrap();
        let approved = Permissions {
            network: vec!["approved.example.com".into()],
            ..Permissions::default()
        };
        let widgets = HashMap::from([(
            "w".to_string(),
            WidgetEntry {
                manifest: Arc::new(declared),
                dir: PathBuf::from("wdir"),
                approved: approved.clone(),
                blocked: None,
            },
        )]);
        let got = Arc::new(Mutex::new(None));
        let g = got.clone();
        let _rig = Rig::start_full(
            widgets,
            data(vec![inst(1, false)]),
            Arc::new(move |ctx: RunContext| {
                *g.lock().unwrap() = Some(ctx.permissions.clone());
                Box::pin(async { Ok(out("x")) })
            }),
        );
        advance(3).await;
        assert_eq!(got.lock().unwrap().clone(), Some(approved));
    }

    #[tokio::test(start_paused = true)]
    async fn statuses_reports_every_visible_instance() {
        let d = Instances {
            instances: vec![inst(1, false), inst(2, true), inst(3, false)],
            groups: vec![Group {
                id: "grp-00000001".into(),
                members: vec![id(3)],
                interval: 8,
            }],
            order: vec![id(1), id(2), "grp-00000001".into()],
        };
        let rig = Rig::start(d, |who| Ok(out(who)));
        let s = rig.handle.statuses();
        assert_eq!(s.len(), 2);
        assert_eq!(s[&id(1)], SlotState::Loading);
        advance(3).await;
        let s = rig.handle.statuses();
        assert_eq!(s.len(), 2);
        assert_eq!(s[&id(1)], SlotState::Ok(out(&id(1))));
        assert_eq!(s[&id(3)], SlotState::Ok(out(&id(3))));
        assert!(!s.contains_key(&id(2)));
    }

    #[tokio::test(start_paused = true)]
    async fn run_settings_include_secrets() {
        let mut first = inst(1, false);
        first.settings.insert("city".into(), json!("Oslo"));
        let got: Arc<Mutex<Option<Map<String, serde_json::Value>>>> = Arc::default();
        let g = got.clone();
        let rig = Rig::start_ctx(data(vec![first]), move |ctx| {
            *g.lock().unwrap() = Some(ctx.settings.clone());
            Box::pin(async { Ok(out("x")) })
        });
        // The first run waits for its start jitter, so this lands before it.
        rig.secrets.set(&id(1), "apiKey", "sk-12345").unwrap();
        // Left from another widget: this one has no setting for it.
        rig.secrets.set(&id(1), "otherKey", "sk-67890").unwrap();
        advance(3).await;
        let settings = got.lock().unwrap().clone().expect("a run");
        assert_eq!(settings["apiKey"], json!("sk-12345"));
        assert!(!settings.contains_key("otherKey"));
        assert_eq!(settings["city"], json!("Oslo"));
        // Nothing secret went into the instance data.
        assert!(!rig.handle.snapshot().instances[0]
            .settings
            .contains_key("apiKey"));
    }

    #[tokio::test(start_paused = true)]
    async fn widget_log_redacts_secret_values() {
        let wdir = tempfile::tempdir().unwrap();
        std::fs::write(
            wdir.path().join("widget.js"),
            "export default async function update({ settings, log }) {\n\
             log(\"key is \" + settings.apiKey);\n\
             console.error(\"bad \" + settings.apiKey);\n\
             throw new Error(\"failed with \" + settings.apiKey);\n}",
        )
        .unwrap();
        let widgets = HashMap::from([(
            "w".to_string(),
            WidgetEntry::bundled(manifest(), wdir.path().to_path_buf()),
        )]);
        let rig = Rig::start_full(
            widgets,
            data(vec![inst(1, false)]),
            Arc::new(|ctx| Box::pin(sandbox::run(ctx))),
        );
        rig.secrets.set(&id(1), "apiKey", "sk-12345").unwrap();
        advance(3).await;
        let lines = rig.handle.logbook().lines(&id(1));
        let texts: Vec<(LogLevel, &str)> =
            lines.iter().map(|l| (l.level, l.text.as_str())).collect();
        assert_eq!(texts.len(), 3, "{texts:?}");
        assert_eq!(texts[0], (LogLevel::Info, "key is [secret]"));
        assert_eq!(texts[1], (LogLevel::Error, "bad [secret]"));
        assert_eq!(texts[2].0, LogLevel::Error);
        assert!(
            texts[2].1.contains("failed with [secret]"),
            "{}",
            texts[2].1
        );
        assert!(lines.iter().all(|l| !l.text.contains("sk-12345")));
        match single_state(&rig.last(), 0) {
            SlotState::Error { message, .. } => {
                assert!(!message.contains("sk-12345"), "{message}");
                assert!(message.contains("[secret]"), "{message}");
            }
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn run_error_across_the_clip_shows_no_part_of_the_secret() {
        const SECRET: &str = "sk-1234567890";
        let wdir = tempfile::tempdir().unwrap();
        // "Error: " (7 chars) + 286 pad puts the secret at char 293, across
        // the 300-char cut.
        std::fs::write(
            wdir.path().join("widget.js"),
            "export default async function update({ settings }) {\n\
             throw new Error(\"x\".repeat(286) + settings.apiKey);\n}",
        )
        .unwrap();
        let widgets = HashMap::from([(
            "w".to_string(),
            WidgetEntry::bundled(manifest(), wdir.path().to_path_buf()),
        )]);
        let rig = Rig::start_full(
            widgets,
            data(vec![inst(1, false)]),
            Arc::new(|ctx| Box::pin(sandbox::run(ctx))),
        );
        rig.secrets.set(&id(1), "apiKey", SECRET).unwrap();
        advance(3).await;
        let lines = rig.handle.logbook().lines(&id(1));
        let last = lines.last().expect("a logbook line");
        assert_eq!(last.level, LogLevel::Error);
        assert!(last.text.contains("xxxx"), "{}", last.text);
        assert!(!last.text.contains(&SECRET[..4]), "{}", last.text);
        match single_state(&rig.last(), 0) {
            SlotState::Error { message, .. } => {
                assert!(!message.contains(&SECRET[..4]), "{message}")
            }
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn unmigrated_secret_in_settings_is_still_redacted() {
        let declared: Manifest = serde_json::from_value(json!({
            "id": "w", "name": "W", "formatVersion": 1, "refresh": 60,
            "settings": [{"key": "apiKey", "label": "API key", "kind": "secret"}]
        }))
        .unwrap();
        let wdir = tempfile::tempdir().unwrap();
        std::fs::write(
            wdir.path().join("widget.js"),
            "export default async function update({ settings, log }) {\n\
             log(\"key is \" + settings.apiKey);\n\
             return { blocks: [] };\n}",
        )
        .unwrap();
        let widgets = HashMap::from([(
            "w".to_string(),
            WidgetEntry::bundled(Arc::new(declared), wdir.path().to_path_buf()),
        )]);
        // Left in instances.json: `migrate` could not move it.
        let mut first = inst(1, false);
        first
            .settings
            .insert("apiKey".into(), json!("sk-unmoved-1"));
        let rig = Rig::start_full(
            widgets,
            data(vec![first]),
            Arc::new(|ctx| Box::pin(sandbox::run(ctx))),
        );
        advance(3).await;
        let lines = rig.handle.logbook().lines(&id(1));
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["key is [secret]"]);
    }

    #[tokio::test(start_paused = true)]
    async fn run_failure_goes_to_logbook() {
        let rig = Rig::start(data(vec![inst(1, false)]), |_| {
            Err(RunError::Script("boom".into()))
        });
        advance(3).await;
        let lines = rig.handle.logbook().lines(&id(1));
        let last = lines.last().expect("a logbook line");
        assert_eq!(last.level, LogLevel::Error);
        assert!(last.text.contains("boom"), "{}", last.text);
    }

    /// The settings window, its widget list and the tooltip all use the
    /// message in the slot's state.
    #[tokio::test(start_paused = true)]
    async fn the_slot_shows_the_message_and_the_log_has_the_full_text() {
        const FULL: &str = "Error: No key at update (widget.js:3)";
        let thrown = || RunError::Thrown {
            message: "No key".into(),
            full: FULL.into(),
        };
        for offline in [false, true] {
            let rig = Rig::start(data(vec![inst(1, false)]), move |_| {
                Err(match offline {
                    true => RunError::Offline(Box::new(thrown())),
                    false => thrown(),
                })
            });
            advance(3).await;
            assert_eq!(
                single_state(&rig.last(), 0),
                SlotState::Error {
                    message: "No key".into(),
                    last: None
                }
            );
            let lines = rig.handle.logbook().lines(&id(1));
            assert_eq!(lines[0].text, format!("script error: {FULL}"));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn try_edit_error_changes_nothing() {
        let rig = Rig::start(data(vec![inst(1, false)]), |_| Ok(out("x")));
        let before = rig.handle.snapshot();
        let r: Result<(), &str> = rig.handle.try_edit(|d| {
            d.instances.clear();
            Err("no")
        });
        assert_eq!(r, Err("no"));
        assert_eq!(rig.handle.snapshot(), before);
        let n = rig.handle.try_edit(|d| {
            d.instances[0].max_width = Some(99);
            Ok::<_, ()>(7)
        });
        assert_eq!(n, Ok(7));
        assert_eq!(rig.handle.snapshot().instances[0].max_width, Some(99));
    }

    /// The strip's `set_hidden` arrives while a settings edit is in the
    /// middle of its closure: it waits for the lock and lands on top, so
    /// neither change is lost.
    #[test]
    fn set_hidden_during_try_edit_is_not_lost() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let handle = rt.block_on(async {
            Scheduler::start_with_runner(
                widgets(),
                data(vec![inst(1, false), inst(2, false)]),
                Arc::new(NoHttp),
                Sources::none(),
                test_store(&dir),
                Arc::new(|_| Box::pin(std::future::pending())),
                dir.path().join("i.json"),
                |_| {},
            )
        });
        let _rt = rt.enter();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let strip = handle.clone();
        let strip_thread = std::thread::spawn(move || {
            go_rx.recv().unwrap();
            strip.set_hidden(&id(1), true);
        });
        handle
            .try_edit(|d| {
                // Let the strip call in now; it must wait for this edit.
                go_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(100));
                d.instances[1].max_width = Some(120);
                Ok::<_, ()>(())
            })
            .unwrap();
        strip_thread.join().unwrap();
        let snap = handle.snapshot();
        assert!(snap.instances[0].hidden, "the strip's hide was lost");
        assert_eq!(snap.instances[1].max_width, Some(120));
        handle.shutdown();
        rt.shutdown_background();
    }

    #[tokio::test(start_paused = true)]
    async fn when_idle_waits_for_the_run_in_flight() {
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let r = ran.clone();
        let rig = Rig::start_ctx(data(vec![inst(1, false)]), move |_ctx| {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(out("x"))
            })
        });
        advance(3).await; // the run is in flight
        rig.handle
            .try_edit(|d| {
                d.instances.clear();
                Ok::<_, ()>(())
            })
            .unwrap();
        rig.handle
            .when_idle(&id(1), move || r.store(true, Ordering::SeqCst));
        assert!(!ran.load(Ordering::SeqCst), "ran while the run was going");
        advance(10).await;
        assert!(ran.load(Ordering::SeqCst));

        // Nothing in flight: runs at once.
        let now = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let n = now.clone();
        rig.handle
            .when_idle(&id(2), move || n.store(true, Ordering::SeqCst));
        assert!(now.load(Ordering::SeqCst));
    }

    /// `entry`, allowed to see what is playing.
    fn media_entry() -> WidgetEntry {
        let mut widget = entry("wdir");
        widget.approved.media = true;
        widget
    }

    /// Instances 1 and 2 are of "w", which may see what is playing, and 3 is
    /// of "plain", which may not.
    fn media_rig(f: impl Fn(RunContext) -> RunFuture + Send + Sync + 'static) -> Rig {
        let mut plain = inst(3, false);
        plain.widget = "plain".into();
        Rig::start_full(
            HashMap::from([
                ("w".to_string(), media_entry()),
                ("plain".to_string(), entry("plain")),
            ]),
            data(vec![inst(1, false), inst(2, true), plain]),
            Arc::new(f),
        )
    }

    fn image(cover: &str) -> Output {
        crate::display::parse(json!({ "blocks": [{ "type": "image", "src": cover }] })).unwrap()
    }

    fn battery_entry() -> WidgetEntry {
        let mut widget = entry("wdir");
        widget.approved.battery = true;
        widget
    }

    /// Instances 1 and 2 are of "w", which may see the battery of devices, 3
    /// of "plain", which may not, and 4 of "player", which may see media.
    fn battery_rig(f: impl Fn(RunContext) -> RunFuture + Send + Sync + 'static) -> Rig {
        let other = |n, widget: &str| {
            let mut i = inst(n, false);
            i.widget = widget.into();
            i
        };
        Rig::start_full(
            HashMap::from([
                ("w".to_string(), battery_entry()),
                ("plain".to_string(), entry("plain")),
                ("player".to_string(), media_entry()),
            ]),
            data(vec![
                inst(1, false),
                inst(2, true),
                other(3, "plain"),
                other(4, "player"),
            ]),
            Arc::new(f),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn asks_for_devices_only_for_a_visible_approved_widget() {
        let rig = battery_rig(|_| Box::pin(async { Ok(out("x")) }));
        let listened = || std::mem::take(&mut *rig.battery.listened.lock().unwrap());
        assert_eq!(listened(), [true]);
        rig.handle.set_hidden(&id(3), true);
        rig.handle.set_hidden(&id(4), true);
        rig.handle.set_hidden(&id(2), false);
        rig.handle.set_hidden(&id(1), true);
        assert_eq!(listened(), [] as [bool; 0], "still one, or not for it");
        rig.handle.set_hidden(&id(2), true);
        assert_eq!(listened(), [false]);
        rig.handle.set_hidden(&id(1), false);
        assert_eq!(listened(), [true]);
        let blocked = WidgetEntry {
            blocked: Some("Review".into()),
            ..battery_entry()
        };
        rig.handle.upsert_widget("w", blocked);
        assert_eq!(listened(), [false]);
        rig.handle.upsert_widget("w", entry("wdir"));
        assert_eq!(listened(), [] as [bool; 0], "it may not see them any more");
        assert_eq!(*rig.media.listened.lock().unwrap(), [true, false]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_devices_are_known_only_while_a_widget_listens() {
        let rig = battery_rig(|_| Box::pin(async { Ok(out("x")) }));
        let levels = || {
            let devices = rig.handle.battery_devices();
            devices.map(|all| all.iter().map(|d| d.level).collect::<Vec<_>>())
        };
        assert_eq!(levels(), Some(vec![]), "nothing is connected");
        *rig.battery.list.lock().unwrap() = vec![device("M", Kind::Mouse, 60)];
        assert_eq!(levels(), Some(vec![60]));
        rig.handle.set_hidden(&id(1), true);
        assert_eq!(levels(), None, "nobody reads them");
        assert_eq!(*rig.battery.listened.lock().unwrap(), [true, false]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_in_the_devices_runs_only_the_widgets_that_see_them() {
        type Got = Vec<(String, Option<Vec<u8>>)>;
        let got: Arc<Mutex<Got>> = Arc::default();
        let sink = got.clone();
        let rig = battery_rig(move |ctx| {
            let levels = ctx.battery.map(|all| all.iter().map(|d| d.level).collect());
            sink.lock().unwrap().push((ctx.instance_id, levels));
            Box::pin(async { Ok(out("x")) })
        });
        let taken = || {
            let mut all = std::mem::take(&mut *got.lock().unwrap());
            all.sort();
            all
        };
        advance(3).await;
        assert_eq!(
            taken(),
            [(id(1), Some(vec![])), (id(3), None), (id(4), None)]
        );
        for levels in [vec![60], vec![59], vec![59, 100], vec![]] {
            let list = levels.iter().map(|l| device("M", Kind::Mouse, *l));
            *rig.battery.list.lock().unwrap() = list.collect();
            rig.handle.battery_changed();
            advance(1).await;
            assert_eq!(taken(), [(id(1), Some(levels))]);
        }
        rig.handle.media_changed();
        advance(1).await;
        assert_eq!(taken(), [(id(4), None)]);
    }

    fn load_entry() -> WidgetEntry {
        let mut widget = entry("wdir");
        widget.approved.load = true;
        let mut manifest = (*widget.manifest).clone();
        manifest.refresh = 2;
        widget.manifest = Arc::new(manifest);
        widget
    }

    /// Instances 1 and 2 are of "w", which may see the load and runs every 2
    /// seconds, and 3 is of "plain", which may not and runs every 10.
    fn load_rig(f: impl Fn(RunContext) -> RunFuture + Send + Sync + 'static) -> Rig {
        let mut plain = inst(3, false);
        plain.widget = "plain".into();
        let mut every_ten = entry("plain");
        let mut manifest = (*every_ten.manifest).clone();
        manifest.refresh = 10;
        every_ten.manifest = Arc::new(manifest);
        Rig::start_full(
            HashMap::from([
                ("w".to_string(), load_entry()),
                ("plain".to_string(), every_ten),
            ]),
            data(vec![inst(1, false), inst(2, false), plain]),
            Arc::new(f),
        )
    }

    /// How often each instance ran since the last look, by its number.
    #[derive(Clone, Default)]
    struct Runs(Arc<Mutex<HashMap<String, usize>>>);

    impl Runs {
        fn add(&self, ctx: &RunContext) {
            *self
                .0
                .lock()
                .unwrap()
                .entry(ctx.instance_id.clone())
                .or_default() += 1;
        }

        fn take(&self) -> [usize; 3] {
            let all = std::mem::take(&mut *self.0.lock().unwrap());
            [1, 2, 3].map(|n| all.get(&id(n)).copied().unwrap_or(0))
        }
    }

    fn only(ids: &[u32]) -> OnScreen {
        OnScreen::Instances(ids.iter().map(|n| id(*n)).collect())
    }

    fn count_runs(runs: &Runs) -> impl Fn(RunContext) -> RunFuture + Send + Sync + 'static {
        let runs = runs.clone();
        move |ctx| {
            runs.add(&ctx);
            Box::pin(async { Ok(out("x")) })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn only_an_approved_widget_gets_the_load() {
        type Got = Vec<(String, Option<Reading>)>;
        let got: Arc<Mutex<Got>> = Arc::default();
        let sink = got.clone();
        let rig = load_rig(move |ctx| {
            sink.lock()
                .unwrap()
                .push((ctx.instance_id, ctx.load.map(|l| l.reading)));
            Box::pin(async { Ok(out("x")) })
        });
        let reading = Reading {
            cpu: Some(0.5),
            ..Default::default()
        };
        *rig.load.reading.lock().unwrap() = reading.clone();
        rig.handle.set_hidden(&id(2), true);
        advance(3).await;
        let got = std::mem::take(&mut *got.lock().unwrap());
        assert!(got.contains(&(id(1), Some(reading))));
        assert!(got.contains(&(id(3), None)));
        let of_w = got.iter().filter(|(i, _)| *i == id(1)).count();
        assert_eq!(rig.load.asked.load(Ordering::SeqCst), of_w);
        // Without such a widget nobody asks.
        rig.handle.set_hidden(&id(1), true);
        let before = rig.load.asked.load(Ordering::SeqCst);
        advance(60).await;
        assert_eq!(rig.load.asked.load(Ordering::SeqCst), before);
    }

    #[tokio::test(start_paused = true)]
    async fn a_load_widget_runs_only_while_it_is_on_screen() {
        let runs = Runs::default();
        let rig = load_rig(count_runs(&runs));
        rig.handle.on_screen(only(&[1, 2, 3]));
        advance(5).await;
        runs.take();
        advance(20).await;
        assert_eq!(runs.take(), [10, 10, 2]);
        // Another member of its group is shown.
        rig.handle.on_screen(only(&[1, 3]));
        advance(20).await;
        assert_eq!(runs.take(), [10, 0, 2]);
        rig.handle.on_screen(OnScreen::Nothing);
        advance(20).await;
        assert_eq!(runs.take(), [0, 0, 2], "the others go on");
        // Back: at once, and then as before.
        rig.handle.on_screen(only(&[2, 3]));
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(runs.take(), [0, 1, 0]);
        advance(20).await;
        assert_eq!(runs.take(), [0, 10, 2]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_short_look_away_does_not_bring_runs_forward() {
        let runs = Runs::default();
        let rig = load_rig(count_runs(&runs));
        rig.handle.on_screen(only(&[1, 2, 3]));
        advance(5).await;
        runs.take();
        for _ in 0..100 {
            rig.handle.on_screen(OnScreen::Nothing);
            tokio::time::sleep(Duration::from_millis(100)).await;
            rig.handle.on_screen(only(&[1, 2, 3]));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let [one, two, _] = runs.take();
        assert!(one <= 11 && two <= 11, "{one} {two}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_load_widget_that_nobody_sees_still_gets_its_first_output() {
        let runs = Runs::default();
        let rig = load_rig(count_runs(&runs));
        rig.handle.on_screen(OnScreen::Nothing);
        advance(8).await;
        assert_eq!(runs.take()[..2], [1, 1]);
        // And what someone asks for.
        rig.handle.refresh_now(&id(1));
        rig.handle.click(&id(2), "go");
        advance(8).await;
        assert_eq!(runs.take()[..2], [1, 1]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_load_widget_that_hides_itself_can_come_back() {
        let runs = Runs::default();
        let counted = count_runs(&runs);
        let rig = load_rig(move |ctx| {
            drop(counted(ctx));
            let hides = crate::display::parse(json!({ "hide": "Not busy" })).unwrap();
            Box::pin(async { Ok(hides) })
        });
        // The strip has nothing of it.
        rig.handle.on_screen(only(&[]));
        advance(5).await;
        runs.take();
        advance(20).await;
        assert_eq!(runs.take(), [10, 10, 2]);
        rig.handle.on_screen(OnScreen::Nothing);
        advance(20).await;
        assert_eq!(runs.take(), [0, 0, 2]);
    }

    #[tokio::test(start_paused = true)]
    async fn coming_on_screen_does_not_skip_the_wait_after_a_failure() {
        let runs = Runs::default();
        let counted = count_runs(&runs);
        let rig = load_rig(move |ctx| {
            drop(counted(ctx));
            Box::pin(async { Err(RunError::Script("broken".into())) })
        });
        rig.handle.on_screen(only(&[1, 2, 3]));
        // After 2, 4, 8 and 16 s the next try is 32 s away.
        advance(34).await;
        runs.take();
        for _ in 0..5 {
            rig.handle.on_screen(OnScreen::Nothing);
            advance(1).await;
            rig.handle.on_screen(only(&[1, 2, 3]));
            advance(1).await;
        }
        assert_eq!(runs.take()[..2], [0, 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_reading_keeps_no_other_widget_waiting() {
        let runs = Runs::default();
        let counted = count_runs(&runs);
        let instances = (1..=MAX_CONCURRENT_RUNS as u32 + 1).map(|n| {
            let mut i = inst(n, n == 3);
            if n == 3 {
                i.widget = "plain".into();
            }
            i
        });
        let rig = Rig::start_full(
            HashMap::from([
                ("w".to_string(), load_entry()),
                ("plain".to_string(), entry("plain")),
            ]),
            data(instances.chain([inst(9, false)]).collect()),
            Arc::new(counted),
        );
        rig.load.slow.store(true, Ordering::SeqCst);
        // All the others wait for their reading by then.
        advance(5).await;
        let readings = rig.load.asked.load(Ordering::SeqCst);
        assert!(readings > MAX_CONCURRENT_RUNS, "{readings}");
        assert_eq!(runs.take(), [0, 0, 0]);
        rig.handle.set_hidden(&id(3), false);
        advance(5).await;
        assert_eq!(runs.take(), [0, 0, 1]);
    }

    #[tokio::test(start_paused = true)]
    async fn listens_only_for_a_visible_approved_widget() {
        let rig = media_rig(|_| Box::pin(async { Ok(out("x")) }));
        let listened = || std::mem::take(&mut *rig.media.listened.lock().unwrap());
        assert_eq!(listened(), [true]);
        rig.handle.set_hidden(&id(3), true);
        rig.handle.set_hidden(&id(2), false);
        rig.handle.set_hidden(&id(1), true);
        assert_eq!(listened(), [] as [bool; 0], "still one, or not for it");
        rig.handle.set_hidden(&id(2), true);
        assert_eq!(listened(), [false]);
        rig.handle.set_hidden(&id(1), false);
        assert_eq!(listened(), [true]);
        rig.handle.remove_widget("w");
        assert_eq!(listened(), [false]);
        rig.handle.upsert_widget("w", media_entry());
        assert_eq!(listened(), [true]);
        let blocked = WidgetEntry {
            blocked: Some("Review".into()),
            ..media_entry()
        };
        rig.handle.upsert_widget("w", blocked);
        assert_eq!(listened(), [false]);
        rig.handle.upsert_widget("w", entry("wdir"));
        assert_eq!(listened(), [] as [bool; 0], "it may not see it any more");
    }

    #[tokio::test(start_paused = true)]
    async fn only_an_approved_widget_gets_media() {
        let got: Arc<Mutex<HashMap<String, bool>>> = Arc::default();
        let sink = got.clone();
        let rig = media_rig(move |ctx| {
            let has = ctx.media.is_some();
            sink.lock().unwrap().insert(ctx.instance_id, has);
            Box::pin(async { Ok(out("x")) })
        });
        advance(3).await;
        let want = HashMap::from([(id(1), true), (id(3), false)]);
        assert_eq!(*got.lock().unwrap(), want);
        // Blocked until the user agrees again.
        got.lock().unwrap().clear();
        let blocked = WidgetEntry {
            blocked: Some("Review".into()),
            ..media_entry()
        };
        rig.handle.upsert_widget("w", blocked);
        rig.handle.media_changed();
        advance(130).await;
        assert!(!got.lock().unwrap().contains_key(&id(1)));
    }

    #[tokio::test(start_paused = true)]
    async fn the_list_is_taken_when_the_run_starts() {
        let titles: Arc<Mutex<Vec<String>>> = Arc::default();
        let sink = titles.clone();
        let rig = media_rig(move |ctx| {
            let sessions = ctx.media.into_iter().flat_map(|m| m.sessions);
            sink.lock().unwrap().extend(sessions.map(|s| s.title));
            Box::pin(async { Ok(out("x")) })
        });
        *rig.media.list.lock().unwrap() = vec![session("p", "old")];
        let places = rig.handle.shared.semaphore.clone();
        let taken = places.acquire_many(MAX_CONCURRENT_RUNS as u32).await;
        advance(5).await;
        *rig.media.list.lock().unwrap() = vec![session("p", "new")];
        rig.handle.media_changed();
        drop(taken);
        advance(5).await;
        assert_eq!(*titles.lock().unwrap(), ["new"], "one run, with the last");
    }

    fn hide(why: &str) -> Output {
        crate::display::parse(json!({ "hide": why })).unwrap()
    }

    /// A widget that may see what is playing, and hides when nothing is.
    fn player_rig(data: Instances) -> Rig {
        let widgets = HashMap::from([
            ("w".to_string(), media_entry()),
            ("plain".to_string(), entry("plain")),
        ]);
        let run = |ctx: RunContext| -> RunFuture {
            let result = match ctx.media {
                Some(m) if m.sessions.is_empty() => hide("Nothing is playing"),
                Some(m) => out(&m.sessions[0].title),
                None => out("plain"),
            };
            Box::pin(async move { Ok(result) })
        };
        Rig::start_full(widgets, data, Arc::new(run))
    }

    fn plain(n: u32) -> Instance {
        Instance {
            widget: "plain".into(),
            ..inst(n, false)
        }
    }

    /// The instances on the strip, a group as its members.
    fn shown(m: &StripModel) -> Vec<Vec<String>> {
        let ids = |slot: &Slot| match &slot.kind {
            SlotKind::Single { instance_id, .. } => vec![instance_id.clone()],
            SlotKind::Group { members, .. } => {
                members.iter().map(|m| m.instance_id.clone()).collect()
            }
        };
        m.slots.iter().map(ids).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_hiding_widget_leaves_the_strip_and_comes_back_by_itself() {
        let rig = player_rig(data(vec![inst(1, false), plain(2)]));
        let play = |list| {
            *rig.media.list.lock().unwrap() = list;
            rig.handle.media_changed();
        };
        advance(3).await;
        assert_eq!(shown(&rig.last()), [[id(2)]]);
        // It is not switched off, and its status is there for the settings.
        assert!(!rig.handle.snapshot().instances[0].hidden);
        assert_eq!(
            rig.handle.statuses()[&id(1)],
            SlotState::Ok(hide("Nothing is playing"))
        );
        play(vec![session("p", "song")]);
        advance(1).await;
        assert_eq!(shown(&rig.last()), [[id(1)], [id(2)]]);
        assert_eq!(single_state(&rig.last(), 0), SlotState::Ok(out("song")));
        play(vec![]);
        advance(1).await;
        assert_eq!(shown(&rig.last()), [[id(2)]]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_group_skips_a_hiding_widget_and_hides_with_its_last_one() {
        let group = |members: [Instance; 2]| Instances {
            groups: vec![Group {
                id: "grp-00000001".into(),
                members: members.iter().map(|i| i.id.clone()).collect(),
                interval: 8,
            }],
            order: vec!["grp-00000001".into()],
            instances: members.into(),
        };
        let mixed = player_rig(group([inst(1, false), plain(2)]));
        let all = player_rig(group([inst(1, false), inst(2, false)]));
        advance(3).await;
        assert_eq!(shown(&mixed.last()), [[id(2)]]);
        assert!(all.last().slots.is_empty());
        for rig in [&mixed, &all] {
            *rig.media.list.lock().unwrap() = vec![session("p", "song")];
            rig.handle.media_changed();
            advance(1).await;
            assert_eq!(shown(&rig.last()), [[id(1), id(2)]]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_hiding_widget_stays_hidden_when_a_run_fails() {
        let calls = Arc::new(AtomicUsize::new(0));
        let rig = Rig::start(data(vec![inst(1, false)]), move |_| {
            match calls.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(hide("No meetings")),
                1 => Err(RunError::Timeout),
                _ => Ok(out("back")),
            }
        });
        advance(3).await;
        assert!(rig.last().slots.is_empty());
        advance(60).await;
        let state = rig.handle.statuses()[&id(1)].clone();
        assert_eq!(state, SlotState::Stale(hide("No meetings")));
        assert!(rig.last().slots.is_empty());
        advance(121).await;
        assert_eq!(single_state(&rig.last(), 0), SlotState::Ok(out("back")));
    }

    /// The settings window reads the state again only after a publish.
    #[tokio::test(start_paused = true)]
    async fn a_new_reason_to_hide_is_published_and_the_same_one_is_not() {
        let calls = Arc::new(AtomicUsize::new(0));
        let rig = Rig::start(data(vec![inst(1, false)]), move |_| {
            match calls.fetch_add(1, Ordering::SeqCst) {
                0 | 1 => Ok(hide("No meetings today")),
                _ => Ok(hide("No meetings tomorrow")),
            }
        });
        advance(3).await;
        let count = rig.count();
        advance(60).await;
        assert_eq!(rig.count(), count);
        advance(60).await;
        assert_eq!(rig.count(), count + 1);
    }

    /// The runs of instance 1, which take `secs` and fail when `fails` says so
    /// for that number, from 1.
    fn media_runs(secs: u64, fails: fn(usize) -> bool) -> (Rig, Arc<AtomicUsize>) {
        let runs = Arc::new(AtomicUsize::new(0));
        let count = runs.clone();
        let rig = media_rig(move |ctx| {
            let mut n = 0;
            if ctx.instance_id == id(1) {
                n = count.fetch_add(1, Ordering::SeqCst) + 1;
            }
            Box::pin(async move {
                advance(secs).await;
                match fails(n) {
                    true => Err(RunError::Timeout),
                    false => Ok(out("x")),
                }
            })
        });
        (rig, runs)
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_runs_the_media_widgets() {
        let calls: Calls = Arc::default();
        let run = counting(calls.clone());
        let rig = media_rig(move |ctx| {
            let result = run(&ctx.instance_id);
            Box::pin(async move { result })
        });
        advance(3).await;
        rig.handle.media_changed();
        advance(1).await;
        assert_eq!([1, 2, 3].map(|n| calls_of(&calls, n)), [2, 0, 1]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_during_a_run_gives_one_more_run() {
        let (rig, runs) = media_runs(5, |_| false);
        advance(3).await;
        for _ in 0..3 {
            rig.handle.media_changed();
        }
        advance(30).await;
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_does_not_bring_the_next_try_forward() {
        // The second run, at 60 s or later, takes 5 s and fails.
        let (rig, runs) = media_runs(5, |n| n == 2);
        advance(10).await;
        rig.handle.media_changed();
        advance(2).await;
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        rig.handle.media_changed();
        advance(20).await;
        rig.handle.media_changed();
        advance(90).await;
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        // The normal retry, 120 s after the failure. It answers the changes.
        advance(20).await;
        assert_eq!(runs.load(Ordering::SeqCst), 3);
        advance(20).await;
        assert_eq!(runs.load(Ordering::SeqCst), 3);
        rig.handle.media_changed();
        advance(1).await;
        assert_eq!(runs.load(Ordering::SeqCst), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn a_click_and_refresh_now_run_after_a_failure() {
        let (rig, runs) = media_runs(0, |_| true);
        advance(3).await;
        rig.handle.media_changed();
        advance(1).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        rig.handle.click(&id(1), "next");
        advance(1).await;
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        rig.handle.media_changed();
        rig.handle.refresh_now(&id(1));
        advance(1).await;
        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn an_output_without_the_permission_has_no_covers() {
        let rig = media_rig(|_| Box::pin(async { Ok(image("cover-1")) }));
        advance(3).await;
        let model = rig.last();
        assert_eq!(single_state(&model, 0), SlotState::Ok(image("cover-1")));
        let mut bare = image("cover-1");
        bare.forget_covers();
        assert_eq!(single_state(&model, 1), SlotState::Ok(bare));
        assert_eq!(
            rig.media.shown.lock().unwrap().last().unwrap(),
            &["cover-1"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_covers_on_screen_are_kept() {
        let runs = AtomicUsize::new(0);
        let rig = media_rig(move |ctx| {
            let mut result = Ok(out("x"));
            if ctx.instance_id == id(1) {
                result = match runs.fetch_add(1, Ordering::SeqCst) {
                    0 => Ok(image("cover-1")),
                    1 => Ok(image("cover-2")),
                    _ => Err(RunError::Timeout),
                };
            }
            Box::pin(async move { result })
        });
        let published = rig.published.clone();
        *rig.media.when_shown.lock().unwrap() = Some(Box::new(move |covers| {
            let model = published.lock().unwrap().last().cloned().unwrap();
            assert_eq!(covers_of(&model.slots), covers, "after the model");
        }));
        advance(3).await;
        rig.handle.media_changed();
        advance(1).await;
        rig.handle.refresh_now(&id(1));
        advance(1).await;
        let stale = SlotState::Stale(image("cover-2"));
        assert_eq!(single_state(&rig.last(), 0), stale);
        assert_eq!(*rig.media.shown.lock().unwrap(), [["cover-1"], ["cover-2"]]);
        rig.handle.set_hidden(&id(1), true);
        assert!(rig.media.shown.lock().unwrap().last().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_bar_counts_from_when_the_list_was_taken() {
        let taken: Arc<Mutex<Option<Instant>>> = Arc::default();
        let sink = taken.clone();
        let rig = media_rig(move |ctx| {
            if let Some(media) = &ctx.media {
                *sink.lock().unwrap() = Some(media.at);
            }
            Box::pin(async {
                advance(4).await;
                Ok(bar(0.01))
            })
        });
        advance(8).await;
        let ran_at = rig.last().ran_at;
        assert_eq!(ran_at.get(&id(1)).copied(), *taken.lock().unwrap());
    }

    #[test]
    fn the_log_file_never_quotes_a_widget_that_sees_media() {
        let quoting = [
            RunError::BadOutput("invalid type: string \"Secret Title\"".into()),
            RunError::Script("Secret Title".into()),
            RunError::Thrown {
                message: "Secret Title".into(),
                full: "Error: Secret Title".into(),
            },
            RunError::Permission("Secret Title".into()),
            RunError::Offline(Box::new(RunError::Script("q=Secret%20Title".into()))),
        ];
        for e in quoting {
            let line = for_log_file(&e, "all of it", true);
            assert!(
                !line.contains("Secret") && !line.contains("all of it"),
                "{line}"
            );
            assert_eq!(for_log_file(&e, "all of it", false), "all of it");
        }
        let line = for_log_file(&RunError::Timeout, "x", true);
        assert!(line.contains("timed out"), "{line}");
    }
}
