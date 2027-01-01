//! Asks Windows which proxy a setup script names for a host. Windows finds,
//! fetches and runs the script, outside Perchbar.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};

use url::Url;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_IO_PENDING, ERROR_SUCCESS};
use windows::Win32::Networking::WinHttp::*;

use super::{server_url, Settings};

/// The proxies to try in this order, where None is no proxy. Never empty.
pub type Answer = Result<Vec<Option<Url>>, Failure>;

/// Gets the answer, on a thread of Windows or before `ask` returns.
pub type Done = Box<dyn FnOnce(Answer) + Send>;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    #[error("automatic detection found no setup script")]
    NothingFound,
    /// Also the answer to automatic detection on a network where a router
    /// answers for the name `wpad`, but has no script.
    #[error("the setup script cannot be fetched")]
    NotFetched,
    #[error("the setup script names no proxy that Perchbar can use")]
    NothingUsable,
    #[error("Windows error {0}")]
    Windows(u32),
}

/// Starts to ask for `https://host/`. Windows tries automatic detection first,
/// then the script, as far as `settings` has them on. It can take 20 seconds
/// when the computer with the script does not answer.
pub fn ask(settings: &Settings, host: &str, done: Done) {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    waiting().insert(id, done);
    if let Err(code) = start(settings, host, id) {
        finish(id, Err(Failure::Windows(code)));
    }
}

/// The questions that Windows still has to answer. A callback finds its own by
/// number, so one that comes late or twice finds nothing and does no harm.
static WAITING: LazyLock<Mutex<HashMap<usize, Done>>> = LazyLock::new(Mutex::default);
static NEXT: AtomicUsize = AtomicUsize::new(1);

fn waiting() -> MutexGuard<'static, HashMap<usize, Done>> {
    WAITING.lock().unwrap_or_else(|p| p.into_inner())
}

fn finish(id: usize, answer: Answer) {
    // On its own line, so that nothing is locked while `done` runs.
    let done = waiting().remove(&id);
    if let Some(done) = done {
        done(answer);
    }
}

/// The WinHTTP session for all questions, as a number, or an error code. It
/// stays open until Perchbar ends.
static SESSION: LazyLock<Result<usize, u32>> = LazyLock::new(|| {
    let events =
        WINHTTP_CALLBACK_FLAG_GETPROXYFORURL_COMPLETE | WINHTTP_CALLBACK_FLAG_REQUEST_ERROR;
    // SAFETY: no text is passed. `on_event` is valid for ever.
    unsafe {
        let session = WinHttpOpen(
            PCWSTR::null(),
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            WINHTTP_FLAG_ASYNC,
        );
        if session.is_null() {
            return Err(last_error());
        }
        let before = WinHttpSetStatusCallback(session, Some(on_event), events, 0);
        // WINHTTP_INVALID_STATUS_CALLBACK
        if before.is_some_and(|f| f as usize == usize::MAX) {
            let code = last_error();
            let _ = WinHttpCloseHandle(session);
            return Err(code);
        }
        Ok(session as usize)
    }
});

fn last_error() -> u32 {
    // SAFETY: always allowed.
    unsafe { windows::Win32::Foundation::GetLastError() }.0
}

fn start(settings: &Settings, host: &str, id: usize) -> Result<(), u32> {
    let session = (*SESSION)? as *const c_void;
    let url = HSTRING::from(format!("https://{host}/"));
    let script = settings.script.as_deref().map(HSTRING::from);
    let mut options = WINHTTP_AUTOPROXY_OPTIONS {
        // Never sign in to get the script.
        fAutoLogonIfChallenged: false.into(),
        ..Default::default()
    };
    if settings.detect {
        options.dwFlags |= WINHTTP_AUTOPROXY_AUTO_DETECT;
        options.dwAutoDetectFlags = WINHTTP_AUTO_DETECT_TYPE_DHCP | WINHTTP_AUTO_DETECT_TYPE_DNS_A;
    }
    if let Some(script) = &script {
        options.dwFlags |= WINHTTP_AUTOPROXY_CONFIG_URL;
        options.lpszAutoConfigUrl = PCWSTR(script.as_ptr());
    }
    let mut resolver = std::ptr::null_mut();
    // SAFETY: the session stays open, and Windows copies the texts and options
    // before the call returns. `on_event` closes the resolver, or this does if
    // no event will come.
    unsafe {
        let code = WinHttpCreateProxyResolver(session, &mut resolver);
        if code != ERROR_SUCCESS.0 {
            return Err(code);
        }
        let code = WinHttpGetProxyForUrlEx(resolver, &url, &options, Some(id));
        if code != ERROR_IO_PENDING.0 {
            let _ = WinHttpCloseHandle(resolver);
            return Err(code);
        }
    }
    Ok(())
}

/// # Safety
/// Only for Windows to call, with what it documents for the two events.
unsafe extern "system" fn on_event(
    resolver: *mut c_void,
    id: usize,
    event: u32,
    info: *mut c_void,
    _len: u32,
) {
    let answer = match event {
        WINHTTP_CALLBACK_STATUS_GETPROXYFORURL_COMPLETE => read_answer(resolver),
        WINHTTP_CALLBACK_STATUS_REQUEST_ERROR => {
            Err(match (*info.cast::<WINHTTP_ASYNC_RESULT>()).dwError {
                ERROR_WINHTTP_AUTODETECTION_FAILED => Failure::NothingFound,
                ERROR_WINHTTP_UNABLE_TO_DOWNLOAD_SCRIPT => Failure::NotFetched,
                code => Failure::Windows(code),
            })
        }
        _ => return,
    };
    let _ = WinHttpCloseHandle(resolver);
    finish(id, answer);
}

/// # Safety
/// `resolver` has just completed its question.
unsafe fn read_answer(resolver: *mut c_void) -> Answer {
    let mut result = WINHTTP_PROXY_RESULT::default();
    let code = WinHttpGetProxyResult(resolver, &mut result);
    if code != ERROR_SUCCESS.0 {
        return Err(Failure::Windows(code));
    }
    let entries = match result.pEntries.is_null() {
        true => &[][..],
        false => std::slice::from_raw_parts(result.pEntries, result.cEntries as usize),
    };
    let proxies: Vec<_> = entries.iter().filter_map(|e| read_entry(e)).collect();
    WinHttpFreeProxyResult(&mut result);
    match proxies.is_empty() {
        true => Err(Failure::NothingUsable),
        false => Ok(proxies),
    }
}

/// None for a kind of proxy that Perchbar cannot use.
///
/// # Safety
/// `entry` comes from `WinHttpGetProxyResult` and is not freed yet.
unsafe fn read_entry(entry: &WINHTTP_PROXY_RESULT_ENTRY) -> Option<Option<Url>> {
    if !entry.fProxy.as_bool() || entry.fBypass.as_bool() {
        return Some(None);
    }
    let kind = match entry.ProxyScheme {
        WINHTTP_INTERNET_SCHEME_HTTP => "http",
        WINHTTP_INTERNET_SCHEME_HTTPS => "https",
        WINHTTP_INTERNET_SCHEME_SOCKS => "socks",
        _ => return None,
    };
    if entry.pwszProxy.is_null() {
        return None;
    }
    let mut host = String::from_utf16_lossy(entry.pwszProxy.as_wide());
    if host.contains(':') && !host.starts_with('[') {
        host = format!("[{host}]");
    }
    server_url(&format!("{host}:{}", entry.ProxyPort), kind).map(Some)
}

#[cfg(test)]
mod tests {
    use super::super::testing::{ask_in_turn, ScriptServer};
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn answer(settings: &Settings, host: &str) -> Answer {
        let (tx, rx) = mpsc::channel();
        ask_in_turn(settings, host, Box::new(move |a| tx.send(a).unwrap()));
        rx.recv_timeout(Duration::from_secs(30)).unwrap()
    }

    fn names(answer: Answer) -> Vec<String> {
        let name = |p: Option<Url>| p.map_or("direct".into(), |p| p.to_string());
        answer.unwrap().into_iter().map(name).collect()
    }

    #[test]
    fn windows_runs_the_script() {
        for (says, expected) in [
            ("PROXY a:81", &["http://a:81/"][..]),
            ("HTTPS a:444", &["https://a:444/"]),
            ("SOCKS a:1080", &["socks4a://a:1080"]),
            ("DIRECT", &["direct"]),
            (
                "PROXY a:81; SOCKS b:1080; DIRECT",
                &["http://a:81/", "socks4a://b:1080", "direct"],
            ),
        ] {
            let server = ScriptServer::says(says);
            let answer = answer(&server.settings(), "api.example.com");
            assert_eq!(names(answer), expected, "{says}");
        }
    }

    #[test]
    fn the_script_decides_per_host_and_gets_only_the_host_name() {
        // It names what it got as the proxy.
        let server = ScriptServer::start(
            "function FindProxyForURL(url, host) {
                if (url == 'https://a.example.com/') return 'PROXY ' + host + ':81';
                return 'DIRECT';
            }",
        );
        let settings = server.settings();
        let a = names(answer(&settings, "a.example.com"));
        assert_eq!(a, ["http://a.example.com:81/"]);
        assert_eq!(names(answer(&settings, "b.example.com")), ["direct"]);
    }

    #[test]
    fn a_script_without_a_usable_proxy_is_a_failure() {
        let settings = ScriptServer::says("SOCKS5 a:1080").settings();
        assert!(answer(&settings, "api.example.com").is_err());
    }

    #[test]
    fn a_missing_script_is_a_failure() {
        let settings = ScriptServer::answering("404 Not Found", "", Duration::ZERO).settings();
        let answer = answer(&settings, "api.example.com");
        assert_eq!(answer, Err(Failure::NotFetched));
    }

    /// On a network that offers no script itself.
    #[test]
    fn the_script_is_used_when_detection_finds_nothing() {
        let server = ScriptServer::says("PROXY a:81");
        let settings = Settings {
            detect: true,
            ..server.settings()
        };
        let a = names(answer(&settings, "api.example.com"));
        assert_eq!(a, ["http://a:81/"]);
    }

    /// On a network that offers no script itself.
    #[test]
    fn detection_that_finds_nothing_says_so() {
        let settings = Settings {
            detect: true,
            ..Default::default()
        };
        let answer = answer(&settings, "api.example.com");
        let nothing = [Err(Failure::NothingFound), Err(Failure::NotFetched)];
        assert!(nothing.contains(&answer), "{answer:?}");
    }
}
