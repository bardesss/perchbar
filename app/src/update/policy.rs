//! When to check for updates and when to install one. Pure: the caller brings
//! the time, in Unix seconds.

use semver::Version;

use crate::update::state::{Installing, UpdateState};

pub const DAY: i64 = 86_400;
/// The wait after a first failed check.
pub const RETRY: i64 = 3_600;
/// How long the user must be away before an install.
pub const IDLE_SECS: u64 = 600;
/// Automatic tries per version.
pub const MAX_TRIES: usize = 2;

/// By semver precedence. An unreadable version is never newer.
pub fn is_newer(version: &str, current: &str) -> bool {
    match (Version::parse(version), Version::parse(current)) {
        (Ok(v), Ok(c)) => v.cmp_precedence(&c).is_gt(),
        _ => false,
    }
}

/// A time in the future counts as passed: a clock that was set back must not
/// block for longer than the normal wait.
fn waited(since: i64, wait: i64, now: i64) -> bool {
    now < since || now.saturating_sub(since) >= wait
}

pub fn check_due(s: &UpdateState, now: i64) -> bool {
    match s.last_failed_check {
        // An hour and a day by turns, so being offline stays cheap.
        Some(failed) => {
            let wait = if s.failed_checks % 2 == 1 { RETRY } else { DAY };
            waited(failed, wait, now)
        }
        None => s.last_check.is_none_or(|last| waited(last, DAY, now)),
    }
}

/// Whether `version` may be installed automatically once more.
pub fn may_try(s: &UpdateState, version: &str, now: i64) -> bool {
    s.tries_version.as_deref() != Some(version)
        || (s.tries.len() < MAX_TRIES && s.tries.iter().all(|&t| waited(t, DAY, now)))
}

/// A failed download waits for the next successful check.
fn download_blocked(s: &UpdateState, now: i64) -> bool {
    s.download_failed_at
        .is_some_and(|failed| failed <= now && s.last_check.is_none_or(|last| last <= failed))
}

pub fn may_install_idle(
    s: &UpdateState,
    current: &str,
    now: i64,
    idle: u64,
    settings_open: bool,
) -> bool {
    idle >= IDLE_SECS && !settings_open && may_install_at_start(s, current, now)
}

pub fn may_install_at_start(s: &UpdateState, current: &str, now: i64) -> bool {
    s.found.as_deref().is_some_and(|version| {
        is_newer(version, current) && may_try(s, version, now) && !download_blocked(s, now)
    })
}

/// Notes that an install of `version` starts. Only automatic ones count as a
/// try.
pub fn record_try(s: &mut UpdateState, version: &str, now: i64, by_hand: bool) {
    s.installing = Some(Installing {
        version: version.to_string(),
        by_hand,
    });
    if by_hand {
        return;
    }
    if s.tries_version.as_deref() != Some(version) {
        s.tries_version = Some(version.to_string());
        s.tries.clear();
    }
    s.tries.push(now);
}

/// Each version is announced once, and not at all when it installs by itself.
pub fn should_announce(s: &UpdateState, version: &str, auto: bool) -> bool {
    !auto && s.announced.as_deref() != Some(version)
}

/// What became of the install that was running at the last exit.
#[derive(Debug, PartialEq, Eq)]
pub enum StartOutcome {
    Nothing,
    Updated(String),
    Failed {
        version: String,
        by_hand: bool,
        gave_up: bool,
    },
}

/// Settles the state at launch, `current` being the version now running.
pub fn on_start(s: &mut UpdateState, current: &str) -> StartOutcome {
    if s.found.as_deref().is_some_and(|v| !is_newer(v, current)) {
        s.found = None;
    }
    let Some(Installing { version, by_hand }) = s.installing.take() else {
        return StartOutcome::Nothing;
    };
    if !is_newer(&version, current) {
        s.last_error = None;
        return StartOutcome::Updated(version);
    }
    s.last_error = Some(format!("Perchbar {version} could not be installed"));
    let gave_up =
        s.tries_version.as_deref() == Some(version.as_str()) && s.tries.len() >= MAX_TRIES;
    StartOutcome::Failed {
        version,
        by_hand,
        gave_up,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::state::{Installing, UpdateState};

    const T: i64 = 1_800_000_000;

    fn s() -> UpdateState {
        UpdateState::default()
    }

    /// 0.5.0 found, checked at `T`.
    fn found() -> UpdateState {
        UpdateState {
            found: Some("0.5.0".into()),
            last_check: Some(T),
            ..s()
        }
    }

    #[test]
    fn newer_follows_semver() {
        assert!(is_newer("0.10.0", "0.9.0"));
        assert!(is_newer("0.5.0", "0.5.0-rc.1"));
        assert!(!is_newer("0.5.0", "0.5.0"));
        assert!(!is_newer("0.5.0+2", "0.5.0+1"));
        assert!(!is_newer("0.4.0", "0.5.0"));
        assert!(!is_newer("new", "0.5.0"));
        assert!(!is_newer("0.5.0", "old"));
    }

    #[test]
    fn check_is_due_at_first_and_after_a_day() {
        assert!(check_due(&s(), T));
        let done = UpdateState {
            last_check: Some(T),
            ..s()
        };
        assert!(!check_due(&done, T + DAY - 1));
        assert!(check_due(&done, T + DAY));
    }

    #[test]
    fn a_last_check_in_the_future_is_due() {
        let st = UpdateState {
            last_check: Some(T + 90 * DAY),
            ..s()
        };
        assert!(check_due(&st, T));
    }

    #[test]
    fn a_failed_check_in_the_future_is_due() {
        for failed_checks in [1, 2] {
            let st = UpdateState {
                last_check: Some(T - DAY),
                last_failed_check: Some(T + 90 * DAY),
                failed_checks,
                ..s()
            };
            assert!(check_due(&st, T), "{failed_checks}");
        }
    }

    #[test]
    fn failed_checks_wait_an_hour_then_a_day() {
        let failed = |n| UpdateState {
            last_check: Some(T - 2 * DAY),
            last_failed_check: Some(T),
            failed_checks: n,
            ..s()
        };
        assert!(!check_due(&failed(1), T + RETRY - 1));
        assert!(check_due(&failed(1), T + RETRY));
        assert!(!check_due(&failed(2), T + RETRY));
        assert!(check_due(&failed(2), T + DAY));
        assert!(check_due(&failed(3), T + RETRY));
    }

    #[test]
    fn two_tries_a_day_apart() {
        let mut st = s();
        assert!(may_try(&st, "0.5.0", T));
        record_try(&mut st, "0.5.0", T, false);
        assert!(!may_try(&st, "0.5.0", T + DAY - 1));
        assert!(may_try(&st, "0.5.0", T + DAY));
        record_try(&mut st, "0.5.0", T + DAY, false);
        assert!(!may_try(&st, "0.5.0", T + 30 * DAY));
        assert!(may_try(&st, "0.5.1", T + DAY));
        record_try(&mut st, "0.5.1", T + DAY, false);
        assert_eq!(st.tries_version.as_deref(), Some("0.5.1"));
        assert_eq!(st.tries, vec![T + DAY]);
    }

    #[test]
    fn a_clock_set_back_does_not_add_tries() {
        let mut st = s();
        record_try(&mut st, "0.5.0", T + 90 * DAY, false);
        assert!(may_try(&st, "0.5.0", T));
        record_try(&mut st, "0.5.0", T, false);
        assert!(!may_try(&st, "0.5.0", T - 90 * DAY));
        assert!(!may_try(&st, "0.5.0", T + DAY));
    }

    #[test]
    fn tries_by_hand_do_not_count() {
        let mut st = s();
        record_try(&mut st, "0.5.0", T, true);
        assert_eq!(
            st.installing,
            Some(Installing {
                version: "0.5.0".into(),
                by_hand: true
            })
        );
        assert!(may_try(&st, "0.5.0", T));
        assert_eq!((st.tries_version, st.tries), (None, vec![]));
    }

    #[test]
    fn idle_install_needs_idle_closed_settings_and_a_good_download() {
        let st = found();
        assert!(may_install_idle(&st, "0.4.0", T, 600, false));
        assert!(!may_install_idle(&st, "0.4.0", T, 599, false));
        assert!(!may_install_idle(&st, "0.4.0", T, 600, true));
        assert!(!may_install_idle(&st, "0.5.0", T, 600, false));
        let bad = UpdateState {
            download_failed_at: Some(T),
            ..st.clone()
        };
        assert!(!may_install_idle(&bad, "0.4.0", T + 60, 600, false));
        let checked_again = UpdateState {
            last_check: Some(T + DAY),
            ..bad
        };
        assert!(may_install_idle(
            &checked_again,
            "0.4.0",
            T + DAY,
            600,
            false
        ));
    }

    #[test]
    fn install_at_start_needs_a_newer_version_and_a_good_download() {
        let st = found();
        assert!(may_install_at_start(&st, "0.4.0", T));
        assert!(!may_install_at_start(&st, "0.5.0", T));
        assert!(!may_install_at_start(&s(), "0.4.0", T));
        let bad = UpdateState {
            download_failed_at: Some(T),
            ..st.clone()
        };
        assert!(!may_install_at_start(&bad, "0.4.0", T + 60));
        let checked_again = UpdateState {
            last_check: Some(T + DAY),
            ..bad
        };
        assert!(may_install_at_start(&checked_again, "0.4.0", T + DAY));
    }

    #[test]
    fn a_download_failure_in_the_future_does_not_block() {
        let st = UpdateState {
            download_failed_at: Some(T + 90 * DAY),
            ..found()
        };
        assert!(may_install_at_start(&st, "0.4.0", T));
    }

    #[test]
    fn no_install_after_the_last_try() {
        let mut st = found();
        record_try(&mut st, "0.5.0", T, false);
        record_try(&mut st, "0.5.0", T + DAY, false);
        assert!(!may_install_at_start(&st, "0.4.0", T + 9 * DAY));
        assert!(!may_install_idle(&st, "0.4.0", T + 9 * DAY, 600, false));
    }

    #[test]
    fn announces_once_and_not_when_automatic() {
        assert!(should_announce(&s(), "0.5.0", false));
        assert!(!should_announce(&s(), "0.5.0", true));
        let told = UpdateState {
            announced: Some("0.5.0".into()),
            ..s()
        };
        assert!(!should_announce(&told, "0.5.0", false));
        assert!(should_announce(&told, "0.5.1", false));
    }

    #[test]
    fn start_after_a_good_install() {
        let mut st = UpdateState {
            found: Some("0.5.0".into()),
            last_error: Some("old".into()),
            ..s()
        };
        record_try(&mut st, "0.5.0", T, false);
        assert_eq!(
            on_start(&mut st, "0.5.0"),
            StartOutcome::Updated("0.5.0".into())
        );
        assert_eq!((st.found, st.installing, st.last_error), (None, None, None));
    }

    #[test]
    fn start_after_failed_installs_gives_up_the_second_time() {
        let failed = |gave_up| StartOutcome::Failed {
            version: "0.5.0".into(),
            by_hand: false,
            gave_up,
        };
        let mut st = UpdateState {
            found: Some("0.5.0".into()),
            ..s()
        };
        record_try(&mut st, "0.5.0", T, false);
        assert_eq!(on_start(&mut st, "0.4.0"), failed(false));
        assert_eq!(on_start(&mut st, "0.4.0"), StartOutcome::Nothing);
        record_try(&mut st, "0.5.0", T + DAY, false);
        assert_eq!(on_start(&mut st, "0.4.0"), failed(true));
        assert_eq!(
            st.last_error.as_deref(),
            Some("Perchbar 0.5.0 could not be installed")
        );
        assert_eq!(st.found.as_deref(), Some("0.5.0"));
    }

    #[test]
    fn start_drops_a_found_version_that_is_not_newer() {
        let mut st = found();
        assert_eq!(on_start(&mut st, "0.6.0"), StartOutcome::Nothing);
        assert_eq!(st.found, None);
    }
}
