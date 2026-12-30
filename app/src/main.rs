// Release builds are GUI programs: no console window when started from
// Explorer or at sign-in. Debug builds keep the console for log output.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tauri::Manager;

use perchbar::commands::AppState;
use perchbar::prefs::{self, Autostart, NoAutostart, Registration, RegistryAutostart};
use perchbar::sandbox::ReqwestClient;
use perchbar::scheduler::Scheduler;
use perchbar::settings_window::{self, ExitDecision, StateBridge};
use perchbar::startup_task::StoreAutostart;
use perchbar::strip::{self, StripEvent};
use perchbar::update::tauri_backend::{AppEnv, TauriBackend};
use perchbar::update::{UpdateService, Updates};
use perchbar::{logger, package, paths, setup};

/// Takes the session-wide `Local\Perchbar` mutex. Returns false when another
/// Perchbar already holds it. The handle is never closed: the mutex lives
/// until the process exits.
fn first_instance() -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    // SAFETY: plain Win32 calls with a static, NUL-terminated name.
    unsafe {
        match CreateMutexW(None, false, w!("Local\\Perchbar")) {
            Ok(_) => GetLastError() != ERROR_ALREADY_EXISTS,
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

/// How long after launch the first daily check may run.
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(2 * 60);
const CHECK_TICK: Duration = Duration::from_secs(60);

/// Settles the last update, then looks at the clock every minute.
async fn keep_checking(updates: Arc<UpdateService>) {
    updates.start().await;
    tokio::time::sleep(FIRST_CHECK_AFTER).await;
    loop {
        updates.tick().await;
        tokio::time::sleep(CHECK_TICK).await;
    }
}

fn main() {
    if !first_instance() {
        // Started again: the user is looking for it, and the strip may be
        // hidden for lack of room. The first one may still be starting up.
        for _ in 0..50 {
            if strip::open_running_settings() {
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
    }
    let place_tx = tx.clone();
    let update_tx = tx.clone();
    let publish_tx = tx.clone();
    let (bridge, bridge_rx) = StateBridge::new();
    let bridge = Arc::new(bridge);
    let sched_bridge = bridge.clone();
    // The same store, shared with the settings commands.
    let sched_secrets = secret_store.clone();
    // The scheduler spawns onto the runtime it starts in, and its runner needs
    // a multi-thread runtime; Tauri's global runtime is one.
    let sched = tauri::async_runtime::block_on(async move {
        Scheduler::start(
            widgets,
            data,
            Arc::new(ReqwestClient::new()),
            sched_secrets,
            move |model| {
                // Runs on scheduler threads under the publish lock: never block.
                let _ = publish_tx.send(StripEvent::Model(model));
                strip::wake();
                sched_bridge.notify();
            },
        )
    });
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

    let updates = (how != Updates::Off).then(|| {
        Arc::new(UpdateService::new(
            Arc::new(TauriBackend::new(app.handle().clone())),
            Arc::new(AppEnv {
                app: app.handle().clone(),
                prefs_path: paths::prefs_file(),
                bridge,
                strip: update_tx,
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
        Box::new(move |place| {
            let _ = place_tx.send(StripEvent::Place(place));
            strip::wake();
        }),
        Box::new(move || asked.as_ref().map(|u| u.view())),
    ));
    if let Some(updates) = updates {
        app.manage(updates.clone());
        if how == Updates::Daily {
            tauri::async_runtime::spawn(keep_checking(updates));
        }
    }
    settings_window::spawn_state_bridge(app.handle(), bridge_rx);
    let quit_handle = app.handle().clone();
    let open_handle = app.handle().clone();
    // "Quit Perchbar" in the strip's menu: an explicit exit code, which the
    // ExitRequested handler below lets through.
    let mut strip_thread = Some(strip::spawn(
        rx,
        sched,
        move || quit_handle.exit(0),
        // Queued for the main thread; the strip never waits.
        move |focus| {
            let app = open_handle.clone();
            let queued = open_handle.run_on_main_thread(move || settings_window::open(&app, focus));
            if let Err(e) = queued {
                log::warn!("cannot open the settings window: {e}");
            }
        },
    ));

    app.run(move |_app, event| match event {
        // Closing the settings window must not end Perchbar; only an
        // explicit exit (code Some) quits.
        tauri::RunEvent::ExitRequested { api, code, .. }
            if settings_window::exit_decision(code) == ExitDecision::Prevent =>
        {
            api.prevent_exit();
        }
        tauri::RunEvent::Exit => {
            let _ = tx.send(StripEvent::Quit);
            strip::wake();
            if let Some(t) = strip_thread.take() {
                join_for(t, STRIP_JOIN_TIMEOUT);
            }
        }
        _ => {}
    });
}
