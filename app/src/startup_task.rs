//! Start with Windows for the Store version, through Windows' startup task.

use std::io;
use std::sync::mpsc;
use std::time::Duration;

use windows::core::h;
use windows::ApplicationModel::{StartupTask, StartupTaskState};

use crate::prefs::{Autostart, AutostartNote};

/// How long to wait for Windows, so a call it never answers holds up neither
/// the start nor the settings window.
const TIMEOUT: Duration = Duration::from_secs(3);

/// Start with Windows through the startup task in the package manifest. Never
/// touches the `Run` key, which belongs to the GitHub version.
pub struct StoreAutostart;

/// Whether the task is on, and what to tell the user about it.
fn read(state: StartupTaskState) -> (bool, Option<AutostartNote>) {
    match state {
        StartupTaskState::Enabled => (true, None),
        StartupTaskState::EnabledByPolicy => (true, Some(AutostartNote::Managed)),
        StartupTaskState::DisabledByUser => (false, Some(AutostartNote::OffInWindows)),
        StartupTaskState::DisabledByPolicy => (false, Some(AutostartNote::Managed)),
        _ => (false, None),
    }
}

/// Runs `call` on a thread of its own, because waiting for Windows on the
/// window thread can block it, and gives up after `limit`.
fn within<T: Send + 'static>(
    limit: Duration,
    call: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("startup-task".into())
        .spawn(move || {
            let _ = tx.send(call());
        })?;
    rx.recv_timeout(limit).unwrap_or_else(|_| {
        let e = "Windows did not answer about the startup task";
        Err(io::Error::new(io::ErrorKind::TimedOut, e))
    })
}

/// The task the package manifest lists.
fn task() -> windows::core::Result<StartupTask> {
    StartupTask::GetAsync(h!("PerchbarStartup"))?.join()
}

/// Off without a note when Windows gives an error.
fn current() -> (bool, Option<AutostartNote>) {
    match within(TIMEOUT, || Ok(task()?.State()?)) {
        Ok(state) => read(state),
        Err(e) => {
            log::warn!("cannot read the startup task: {e}");
            (false, None)
        }
    }
}

/// Whether the task ended up as asked. Windows does not report a refusal as
/// an error.
fn changed(on: bool, state: StartupTaskState) -> io::Result<()> {
    if read(state).0 == on {
        return Ok(());
    }
    let e = format!("Windows left the startup task in state {}", state.0);
    Err(io::Error::other(e))
}

impl Autostart for StoreAutostart {
    fn enabled(&self) -> bool {
        current().0
    }

    fn state(&self) -> (bool, Option<AutostartNote>) {
        current()
    }

    fn set(&self, on: bool) -> io::Result<()> {
        let state = within(TIMEOUT, move || {
            let task = task()?;
            if on {
                return Ok(task.RequestEnableAsync()?.join()?);
            }
            task.Disable()?;
            Ok(task.State()?)
        })?;
        changed(on, state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_state_windows_can_report() {
        for (state, want) in [
            (StartupTaskState::Disabled, (false, None)),
            (
                StartupTaskState::DisabledByUser,
                (false, Some(AutostartNote::OffInWindows)),
            ),
            (StartupTaskState::Enabled, (true, None)),
            (
                StartupTaskState::DisabledByPolicy,
                (false, Some(AutostartNote::Managed)),
            ),
            (
                StartupTaskState::EnabledByPolicy,
                (true, Some(AutostartNote::Managed)),
            ),
            // One that a later Windows version may add.
            (StartupTaskState(99), (false, None)),
        ] {
            assert_eq!(read(state), want, "{state:?}");
        }
    }

    #[test]
    fn a_change_windows_refuses_is_an_error() {
        assert!(changed(true, StartupTaskState::Enabled).is_ok());
        assert!(changed(true, StartupTaskState::DisabledByUser).is_err());
        assert!(changed(true, StartupTaskState::DisabledByPolicy).is_err());
        assert!(changed(false, StartupTaskState::Disabled).is_ok());
        assert!(changed(false, StartupTaskState::EnabledByPolicy).is_err());
    }

    #[test]
    fn a_call_windows_never_answers_ends_in_an_error() {
        let (_keep, never) = mpsc::channel::<()>();
        let got = within(Duration::from_millis(20), move || {
            let _ = never.recv();
            Ok(())
        });
        assert_eq!(got.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn a_call_that_answers_in_time_passes_its_result_on() {
        assert_eq!(within(Duration::from_secs(5), || Ok(7)).unwrap(), 7);
        let refused = within::<()>(Duration::from_secs(5), || Err(io::Error::other("refused")));
        assert_eq!(refused.unwrap_err().to_string(), "refused");
    }
}
