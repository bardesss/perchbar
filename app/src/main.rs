// Release builds are GUI programs: no console window when started from
// Explorer or at sign-in. Debug builds keep the console for log output.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::future::Future;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tauri::Manager;
use windows::core::PCWSTR;

use perchbar::commands::AppState;
use perchbar::link::View;
use perchbar::media::WindowsMedia;
use perchbar::prefs::{self, Autostart, NoAutostart, Registration, RegistryAutostart};
use perchbar::sandbox::ReqwestClient;
use perchbar::scheduler::{Scheduler, SchedulerHandle, Sources};
use perchbar::settings_window::{self, ExitDecision, StateBridge};
use perchbar::startup_task::StoreAutostart;
use perchbar::strip::{self, StripEvent};
use perchbar::update::tauri_backend::{AppEnv, TauriBackend};
use perchbar::update::{helper, leftovers, policy, UpdateService, Updates};
use perchbar::{logger, package, paths, setup};

/// Takes the session-wide `Local\Perchbar` mutex. Returns false when another
/// Perchbar already holds it. That one's handle is never closed: the mutex
/// lives until the process exits.
fn first_instance() -> bool {
    claim(helper::MUTEX)
}

fn claim(mutex: PCWSTR) -> bool {
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    // SAFETY: plain Win32 calls with a static, NUL-terminated name.
    unsafe {
        match CreateMutexW(None, false, mutex) {
            // Closed at once: this process still waits for the first one to
            // answer, and must not pass for a running Perchbar.
            Ok(handle) if GetLastError() == ERROR_ALREADY_EXISTS => {
                let _ = CloseHandle(handle);
                false
            }
            Ok(_) => true,
            // Without the mutex we cannot tell; running is the safer guess.
            Err(_) => true,
        }
    }
}

/// How long exit waits for the strip thread to tear down.
const STRIP_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Joins `t` if it finishes within `timeout`; otherwise leaves it running
/// (the process is exiting anyway) so a hung Explorer cannot hang exit.
fn join_for(t: JoinHandle<()>, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while !t.is_finished() {
        if Instant::now() >= deadline {
            log::warn!("strip thread did not stop within {timeout:?}");
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = t.join();
}

/// Takes the strip down before Perchbar ends, whichever way it ends.
#[derive(Clone)]
struct StripStopper {
    events: mpsc::Sender<StripEvent>,
    /// None once it was joined, or given up on.
    thread: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl StripStopper {
    fn new(events: mpsc::Sender<StripEvent>, thread: JoinHandle<()>) -> StripStopper {
        StripStopper {
            events,
            thread: Arc::new(Mutex::new(Some(thread))),
        }
    }

    /// Waits for the strip at most [`STRIP_JOIN_TIMEOUT`]. Only the first call
    /// does the work; one at the same time waits for it.
    fn stop(&self) {
        let mut thread = self.thread.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(t) = thread.take() {
            let _ = self.events.send(StripEvent::Quit);
            strip::wake();
            join_for(t, STRIP_JOIN_TIMEOUT);
        }
    }
}

/// How long after launch the first daily check may run.
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(2 * 60);
const CHECK_TICK: Duration = Duration::from_secs(60);
const AFTER_PANIC: Duration = Duration::from_secs(policy::RETRY as u64);

/// Settles the last update, then looks at the clock every minute.
async fn keep_checking(updates: Arc<UpdateService>) {
    let starting = updates.clone();
    panics(async move { starting.start().await }).await;
    tauri::async_runtime::spawn(clean_up(updates.clone()));
    tokio::time::sleep(FIRST_CHECK_AFTER).await;
    keep_ticking(|| {
        let updates = updates.clone();
        async move { updates.tick().await }
    })
    .await;
}

/// Runs `tick` every minute. After a panic the check is still due, so then the
/// next one waits longer.
async fn keep_ticking<F>(mut tick: impl FnMut() -> F)
where
    F: Future<Output = ()> + Send + 'static,
{
    loop {
        let wait = if panics(tick()).await {
            AFTER_PANIC
        } else {
            CHECK_TICK
        };
        tokio::time::sleep(wait).await;
    }
}

/// Runs `work` in a task of its own, which keeps a panic to itself. Returns
/// whether there was one.
async fn panics(work: impl Future<Output = ()> + Send + 'static) -> bool {
    let panicked = tokio::spawn(work).await.is_err_and(|e| e.is_panic());
    if panicked {
        log::error!("updating panicked");
    }
    panicked
}

/// When the last installer and helper are done for sure.
const CLEAN_AGAIN_AFTER: Duration = Duration::from_secs(10 * 60);

/// Deletes what earlier updates left in the temp folder.
async fn clean_up(updates: Arc<UpdateService>) {
    let clean = || leftovers::clean(&std::env::temp_dir());
    updates.tidy(clean).await;
    tokio::time::sleep(CLEAN_AGAIN_AFTER).await;
    updates.tidy(clean).await;
}

fn main() {
    // Before anything else: a helper has no log, no mutex and no window.
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    if first.as_ref().is_some_and(|a| a == helper::FLAG) {
        helper::main(args);
        return;
    }
    // Started by a click on a notification.
    let mut view = first.and_then(|a| View::from_arg(&a));
    if !first_instance() {
        // Started again: the user is looking for it, and the strip may be
        // hidden for lack of room. The first one may still be starting up.
        for _ in 0..50 {
            if strip::open_running_settings(view) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        return;
    }
    if let Err(e) = logger::init(&paths::log_file()) {
        eprintln!("cannot open {}: {e}", paths::log_file().display());
    }
    log::info!(
        "Perchbar {} starting, data in {}",
        env!("CARGO_PKG_VERSION"),
        paths::data_dir().display()
    );
    if let Some(name) = package::full_name() {
        log::info!("running from package {name}");
    }

    // Dev and test runs (PERCHBAR_DATA_DIR set) must not register themselves
    // to start with Windows.
    let dev_mode = std::env::var_os(paths::DATA_DIR_ENV).is_some_and(|v| !v.is_empty());
    let exe = std::env::current_exe();
    let registration = Registration::pick(dev_mode, package::full_name().is_some());
    let autostart: Arc<dyn Autostart + Send + Sync> = match (registration, &exe) {
        (Registration::StartupTask, _) => Arc::new(StoreAutostart),
        (Registration::RunKey, Ok(exe)) => Arc::new(RegistryAutostart { exe: exe.clone() }),
        _ => Arc::new(NoAutostart),
    };
    match &exe {
        Ok(exe) => {
            if dev_mode {
                log::info!("autostart skipped in dev mode");
            }
            prefs::startup(&paths::prefs_file(), autostart.as_ref(), exe);
        }
        Err(e) => log::warn!("cannot find own exe, Start with Windows unchanged: {e}"),
    }

    let setup::Boot {
        widgets,
        data,
        secrets: secret_store,
    } = setup::boot(&paths::data_dir());

    let (tx, rx) = mpsc::channel();
    if let Some(p) = prefs::load(&paths::prefs_file()) {
        // The strip reads it before it first shows.
        let _ = tx.send(StripEvent::Place(p.place()));
        let _ = tx.send(StripEvent::Dots(p.show_dots));
    }
    let settings_tx = tx.clone();
    let update_tx = tx.clone();
    let publish_tx = tx.clone();
    let (bridge, bridge_rx) = StateBridge::new();
    let bridge = Arc::new(bridge);
    let sched_bridge = bridge.clone();
    // The same store, shared with the settings commands.
    let sched_secrets = secret_store.clone();
    let covers = strip::covers();
    // The scheduler and the threads of its sources need each other. A change before the
    // scheduler is there needs nothing: its first runs read the list.
    let to_run: Arc<OnceLock<SchedulerHandle>> = Arc::default();
    let (runs, battery_runs) = (to_run.clone(), to_run.clone());
    let media = WindowsMedia::start(covers.clone(), move || {
        if let Some(sched) = runs.get() {
            sched.media_changed();
        }
    });
    let battery_bridge = bridge.clone();
    let battery = perchbar::battery::start(move || {
        if let Some(sched) = battery_runs.get() {
            sched.battery_changed();
        }
        // The settings page lists the devices. One that is not on the taskbar
        // changes nothing in the strip, so that would not tell the page.
        battery_bridge.notify();
    });
    let sources = Sources {
        media,
        battery,
        load: perchbar::load::of_windows(),
    };
    // The scheduler spawns onto the runtime it starts in, and its runner needs
    // a multi-thread runtime; Tauri's global runtime is one.
    let sched = tauri::async_runtime::block_on(async move {
        Scheduler::start(
            widgets,
            data,
            Arc::new(ReqwestClient::new()),
            sources,
            sched_secrets,
            move |model| {
                // Runs on scheduler threads under the publish lock: never block.
                let _ = publish_tx.send(StripEvent::Model(model));
                strip::wake();
                sched_bridge.notify();
            },
        )
    });
    let _ = to_run.set(sched.clone());
    let how = Updates::pick(dev_mode, package::full_name().is_some());
    let mut builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(settings_window::invoke_handler());
    if how != Updates::Off {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }
    let app = builder
        .build(tauri::generate_context!())
        .expect("failed to build Perchbar");

    let quit_handle = app.handle().clone();
    let open_handle = app.handle().clone();
    // "Quit Perchbar" in the strip's menu: an explicit exit code, which the
    // ExitRequested handler below lets through.
    let strip_thread = strip::spawn(
        rx,
        sched.clone(),
        covers,
        move || quit_handle.exit(0),
        // Queued for the main thread; the strip never waits.
        move |focus| settings_window::open_later(&open_handle, focus),
    );
    let strip_stopper = StripStopper::new(tx, strip_thread);

    let updates = (how != Updates::Off).then(|| {
        let stopper = strip_stopper.clone();
        Arc::new(UpdateService::new(
            Arc::new(TauriBackend::new(
                app.handle().clone(),
                paths::update_file(),
                move || stopper.stop(),
            )),
            Arc::new(AppEnv {
                app: app.handle().clone(),
                prefs_path: paths::prefs_file(),
                bridge,
                strip: update_tx,
                may_act_alone: exe.as_ref().is_ok_and(|exe| how.may_act_alone(exe)),
            }),
            paths::update_file(),
            env!("CARGO_PKG_VERSION"),
        ))
    });
    let asked = updates.clone();
    // Managed before `run`, so before a settings window can open and ask.
    app.manage(AppState::new(
        sched.clone(),
        secret_store,
        sched.logbook(),
        autostart,
        paths::data_dir(),
        Box::new(move |event| {
            let _ = settings_tx.send(event);
            strip::wake();
        }),
        Box::new(move || asked.as_ref().map(|u| u.view())),
    ));
    app.manage(how);
    if let Some(updates) = updates {
        app.manage(updates.clone());
        if how == Updates::Daily {
            tauri::async_runtime::spawn(keep_checking(updates));
        }
    }
    settings_window::spawn_state_bridge(app.handle(), bridge_rx);

    app.run(move |app, event| match event {
        tauri::RunEvent::Ready => {
            if let Some(view) = view.take() {
                settings_window::open(app, Some(view.focus().to_string()));
            }
        }
        // Closing the settings window must not end Perchbar; only an
        // explicit exit (code Some) quits.
        tauri::RunEvent::ExitRequested { api, code, .. }
            if settings_window::exit_decision(code) == ExitDecision::Prevent =>
        {
            api.prevent_exit();
        }
        tauri::RunEvent::Exit => {
            strip_stopper.stop();
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_perchbar_does_not_keep_the_mutex() {
        use windows::core::{Owned, HSTRING};
        use windows::Win32::System::Threading::CreateMutexW;
        // Other runs of the tests on this PC see the same mutexes.
        let name = format!("Local\\Perchbar-test-claim-{}", std::process::id());
        let name = HSTRING::from(name);
        let name = PCWSTR(name.as_ptr());
        // SAFETY: `name` is valid until the test ends; the new handle has one owner.
        let first = unsafe { Owned::new(CreateMutexW(None, false, name).unwrap()) };
        assert!(!claim(name));
        drop(first);
        assert!(claim(name));
    }

    #[tokio::test(start_paused = true)]
    async fn the_checks_go_on_after_a_panic() {
        let begin = tokio::time::Instant::now();
        let mut ticks = Vec::new();
        let ticking = keep_ticking(|| {
            ticks.push(begin.elapsed().as_secs());
            let first = ticks.len() == 1;
            async move { assert!(!first, "the first tick") }
        });
        let hour = Duration::from_secs(3600);
        let _ = tokio::time::timeout(hour + CHECK_TICK * 3 / 2, ticking).await;
        assert_eq!(ticks, [0, 3600, 3660]);
    }

    #[test]
    fn the_strip_stops_once_for_everyone() {
        let (tx, rx) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let strip = std::thread::spawn(move || {
            assert!(matches!(rx.recv(), Ok(StripEvent::Quit)));
            std::thread::sleep(Duration::from_millis(100));
            let _ = done_tx.send(rx);
        });
        let stopper = StripStopper::new(tx, strip);
        let other = stopper.clone();
        let both = [stopper, other].map(|s| {
            std::thread::spawn(move || {
                s.stop();
            })
        });
        for t in both {
            t.join().unwrap();
        }
        let rx = done
            .try_recv()
            .expect("stop returns when the strip is down");
        assert!(rx.try_recv().is_err(), "a second Quit");
    }
}
