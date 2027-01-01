//! The proxy that is set in Windows, for widgets and for updates.
//!
//! Not reqwest's `system-proxy` feature: that takes `https=proxy:81` for the
//! name of a computer, skips some exceptions and reads the settings only when a
//! client is built. A proxy that asks for a sign-in is not supported here either.

use std::collections::HashMap;
use std::ffi::OsString;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use url::{Host, Url};

mod script;
use script::{Answer, Done, Failure};

/// How long a request waits for Windows to find and run a setup script.
const ANSWER_LIMIT: Duration = Duration::from_secs(3);
/// How long a proxy that cannot be reached is at the end of the list.
const ASIDE: Duration = Duration::from_secs(5 * 60);

/// The proxy settings of Windows, as Windows writes them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// Whether to look for a setup script on the network.
    pub detect: bool,
    /// The address of a setup script.
    pub script: Option<String>,
    /// `proxy:8080` for everything, or one per kind of address:
    /// `http=proxy:80;https=proxy:81`. `socks=` is for all kinds.
    pub servers: String,
    /// Addresses that do not go through the proxy: `*.example.com;<local>`.
    pub exceptions: String,
}

impl Settings {
    /// What is set in Windows now. None if Windows does not say.
    pub fn read() -> Option<Settings> {
        use windows::Win32::Networking::WinHttp::{
            WinHttpGetIEProxyConfigForCurrentUser, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG,
        };

        let mut config = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
        // SAFETY: `config` is valid for the call, which fills it in.
        if let Err(e) = unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut config) } {
            log::debug!("cannot read the proxy settings: {e}");
            return None;
        }
        // SAFETY: Windows filled these in; each is used only here.
        let [script, servers, exceptions] = unsafe {
            [
                take(config.lpszAutoConfigUrl),
                take(config.lpszProxy),
                take(config.lpszProxyBypass),
            ]
        };
        Some(Settings {
            detect: config.fAutoDetect.as_bool(),
            script: script.filter(|s| !s.trim().is_empty()),
            servers: servers.unwrap_or_default(),
            exceptions: exceptions.unwrap_or_default(),
        })
    }

    /// Whether Windows has to look for a proxy.
    fn has_script(&self) -> bool {
        self.detect || self.script.is_some()
    }

    /// The manual proxy for a request to `url`.
    fn manual_proxy(&self, url: &Url) -> Option<Url> {
        if !may_use_proxy(url) || self.is_exception(url) {
            return None;
        }
        let (mut for_all, mut socks) = (None, None);
        for entry in split(&self.servers) {
            match entry.split_once('=') {
                Some((kind, server)) if kind.eq_ignore_ascii_case("https") => {
                    return server_url(server, "http");
                }
                Some((kind, server)) if kind.eq_ignore_ascii_case("socks") => {
                    socks = socks.or(server_url(server, "socks"));
                }
                Some(_) => {}
                None => for_all = for_all.or(Some(entry)),
            }
        }
        match for_all {
            Some(server) => server_url(server, "http"),
            None => socks,
        }
    }

    fn is_exception(&self, url: &Url) -> bool {
        let Some(host) = url.host() else {
            return true;
        };
        let name = host.to_string().to_ascii_lowercase();
        let local = matches!(host, Host::Domain(_)) && !name.contains('.');
        split(&self.exceptions).any(|entry| {
            if entry.eq_ignore_ascii_case("<local>") {
                return local;
            }
            let entry = entry.to_ascii_lowercase();
            let entry = match entry.split_once("://") {
                Some(("https", rest)) => rest,
                Some(_) => return false,
                None => &entry,
            };
            let (pattern, port) = split_port(entry);
            port.is_none_or(|p| Some(p) == url.port_or_known_default()) && matches(pattern, &name)
        })
    }
}

/// Only https goes through a proxy: Perchbar asks for nothing else. This PC
/// itself is always an exception in Windows too.
fn may_use_proxy(url: &Url) -> bool {
    let this_pc = match url.host() {
        None => true,
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => Ipv4Addr::is_loopback(&ip),
        Some(Host::Ipv6(ip)) => Ipv6Addr::is_loopback(&ip),
    };
    url.scheme() == "https" && !this_pc
}

/// Copies and frees a text that Windows allocated.
///
/// # Safety
/// `text` is null or a valid text from `GlobalAlloc` that nothing else uses.
unsafe fn take(text: windows::core::PWSTR) -> Option<String> {
    use windows::Win32::Foundation::{GlobalFree, HGLOBAL};

    if text.is_null() {
        return None;
    }
    let copy = String::from_utf16_lossy(text.as_wide());
    let _ = GlobalFree(Some(HGLOBAL(text.0.cast())));
    Some(copy)
}

/// Windows separates entries with semicolons or spaces.
fn split(list: &str) -> impl Iterator<Item = &str> {
    list.split(|c: char| c == ';' || c.is_whitespace())
        .filter(|entry| !entry.is_empty())
}

/// The address in the form reqwest knows. `plain` is the kind of proxy when
/// `server` does not say it. None for a kind that Perchbar cannot use.
fn server_url(server: &str, plain: &str) -> Option<Url> {
    let (kind, address) = server.split_once("://").unwrap_or((plain, server));
    // With SOCKS the proxy looks up the host name, also where Windows means the
    // plain version 4: reqwest would send that only the first address of a
    // website, and it cannot hold an IPv6 address.
    let scheme = match kind.to_ascii_lowercase().as_str() {
        "http" => "http",
        "https" => "https",
        "socks" | "socks4" | "socks4a" => "socks4a",
        "socks5" | "socks5h" => "socks5h",
        _ => return None,
    };
    Url::parse(&format!("{scheme}://{address}"))
        .ok()
        .filter(|u| u.host_str().is_some_and(|h| !h.is_empty()))
}

/// Splits `host:81`. An IPv6 address holds colons of its own.
fn split_port(entry: &str) -> (&str, Option<u16>) {
    match entry.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') || host.ends_with(']') => match port.parse() {
            Ok(port) => (host, Some(port)),
            Err(_) => (entry, None),
        },
        _ => (entry, None),
    }
}

/// Whether `text` matches `pattern`, where `*` stands for any text.
fn matches(pattern: &str, text: &str) -> bool {
    let Some((start, rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let Some(mut text) = text.strip_prefix(start) else {
        return false;
    };
    let mut parts: Vec<&str> = rest.split('*').collect();
    let end = parts.pop().unwrap_or_default();
    for part in parts {
        match text.find(part) {
            Some(at) => text = &text[at + part.len()..],
            None => return false,
        }
    }
    text.ends_with(end)
}

/// Whether `e` says that no connection was made at all: the name lookup or the
/// TCP connection failed with an error from Windows. With a proxy, that is the
/// connection to the proxy.
pub fn no_connection(e: &(dyn std::error::Error + 'static)) -> bool {
    use std::io::ErrorKind::{ConnectionAborted, ConnectionReset};
    std::iter::successors(e.source(), |e| e.source()).any(|e| {
        match e.downcast_ref::<std::io::Error>() {
            Some(e) => {
                e.raw_os_error().is_some()
                    && !matches!(e.kind(), ConnectionAborted | ConnectionReset)
            }
            // For a SOCKS proxy hyper-util does not pass on the error from Windows.
            None => e.to_string().ends_with(NO_SOCKS_CONNECTION),
        }
    })
}

/// How hyper-util ends its error when it cannot connect to a SOCKS proxy.
const NO_SOCKS_CONNECTION: &str = "failed to create underlying connection";

/// Where the clients ask which proxy to use. They ask again for each new
/// connection, and the widgets for each request, so a change in Windows works
/// without a restart.
///
/// The order is that of Windows: automatic detection, the setup script, the
/// manual proxy, no proxy.
#[derive(Clone)]
pub struct Proxies(Arc<Inner>);

/// [`script::ask`], or what a test puts in its place.
type Ask = dyn Fn(&Settings, &str, Done) + Send + Sync;

struct Inner {
    read: Box<dyn Fn() -> Option<Settings> + Send + Sync>,
    ask: Box<Ask>,
    known: Mutex<Known>,
    /// Told about each answer.
    answered: Condvar,
    /// See [`Proxies::proxy_to_connect`].
    last: Mutex<Option<Url>>,
}

/// What setup scripts said, under one state of the settings.
#[derive(Default)]
struct Known {
    settings: Settings,
    /// Counts the changes of `settings`: an answer to an older question does
    /// not count.
    round: u64,
    hosts: HashMap<String, Asked>,
    /// Proxies that could not be reached, and when.
    aside: HashMap<Url, Instant>,
    /// Whether the log says that the script does not work.
    warned: bool,
}

/// What is known about one host.
#[derive(Default)]
struct Asked {
    running: bool,
    answer: Option<Answer>,
}

impl Known {
    /// Forgets everything if the settings are not the same any more.
    fn follow(&mut self, settings: &Settings) {
        if self.settings != *settings {
            *self = Known {
                settings: settings.clone(),
                round: self.round + 1,
                ..Default::default()
            };
        }
    }

    /// Returns what to log: something only when the script stops or starts
    /// working, not for each request.
    fn store(&mut self, host: &str, answer: Answer) -> Option<String> {
        let asked = self.hosts.entry(host.to_string()).or_default();
        *asked = Asked {
            running: false,
            answer: Some(answer),
        };
        let failure = self.hosts.keys().find_map(|host| self.failure(host));
        let failure = failure.cloned();
        let failed = failure.is_some();
        if failed == std::mem::replace(&mut self.warned, failed) {
            return None;
        }
        Some(match failure {
            Some(f) => format!("cannot use the proxy setup script set in Windows: {f}"),
            None => "the proxy setup script set in Windows works again".to_string(),
        })
    }

    /// Why the last answer for `host` is not one. None if all is well, also
    /// when automatic detection has nothing to find, as on most networks.
    fn failure(&self, host: &str) -> Option<&Failure> {
        let failure = self.hosts.get(host)?.answer.as_ref()?.as_ref().err()?;
        let nothing = matches!(failure, Failure::NothingFound | Failure::NotFetched);
        let normal = nothing && self.settings.script.is_none();
        (!normal).then_some(failure)
    }

    /// The proxies for `host`. None without a usable answer.
    fn list(&self, host: &str) -> Option<&[Option<Url>]> {
        let answer = self.hosts.get(host)?.answer.as_ref()?;
        answer.as_deref().ok()
    }

    /// The proxy for `url` in `settings`, with the answers there are now. If the
    /// settings changed while it waited for them, those are for the new ones.
    fn proxy(&self, settings: &Settings, url: &Url) -> Option<Url> {
        let host = url.host_str().filter(|_| may_use_proxy(url))?;
        match self.list(host).filter(|_| settings.has_script()) {
            Some(list) => self.first(list, Instant::now()),
            None => settings.manual_proxy(url),
        }
    }

    /// The first proxy in `list` that was not aside at `now`, or else the first.
    fn first(&self, list: &[Option<Url>], now: Instant) -> Option<Url> {
        let aside = |p: &Url| {
            let at = self.aside.get(p);
            at.is_some_and(|at| *at <= now && now.duration_since(*at) < ASIDE)
        };
        let usable = |p: &&Option<Url>| !p.as_ref().is_some_and(aside);
        list.iter().find(usable).or(list.first())?.clone()
    }
}

impl Inner {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Asks Windows for each of `hosts`, and waits a while for the answers. A
    /// question that is still running is not asked again.
    fn ask_for(self: &Arc<Self>, settings: &Settings, hosts: &[String]) {
        let mut known = self.known();
        known.follow(settings);
        let round = known.round;
        let mut new = Vec::new();
        for host in hosts {
            let asked = known.hosts.entry(host.clone()).or_default();
            if !std::mem::replace(&mut asked.running, true) {
                new.push(host);
            }
        }
        // An answer can come before `ask` returns.
        drop(known);
        for host in new {
            let (this, name) = (self.clone(), host.clone());
            let done = move |answer| this.store(round, &name, answer);
            (self.ask)(settings, host, Box::new(done));
        }
        let waits = |known: &mut Known| {
            let running = |h: &String| known.hosts.get(h).is_some_and(|a| a.running);
            known.round == round && hosts.iter().any(running)
        };
        let _ = self
            .answered
            .wait_timeout_while(self.known(), ANSWER_LIMIT, waits);
    }

    fn store(&self, round: u64, host: &str, answer: Answer) {
        let mut known = self.known();
        if known.round != round {
            return;
        }
        let failed = answer.is_err();
        let line = known.store(host, answer);
        drop(known);
        self.answered.notify_all();
        match line {
            Some(line) if failed => log::warn!("{line}"),
            Some(line) => log::info!("{line}"),
            None => {}
        }
    }
}

impl Proxies {
    /// The proxy set in Windows. None if an environment variable sets one:
    /// reqwest uses that by itself, and it comes first.
    pub fn windows() -> Option<Proxies> {
        Self::unless_in(|name| std::env::var_os(name))
    }

    fn unless_in(environment: impl Fn(&str) -> Option<OsString>) -> Option<Proxies> {
        let set = |name| environment(name).is_some_and(|v| !v.is_empty());
        // Windows ignores the case of these names.
        if ["HTTPS_PROXY", "ALL_PROXY"].into_iter().any(set) {
            return None;
        }
        Some(Proxies::new(Settings::read, script::ask))
    }

    fn new(
        read: impl Fn() -> Option<Settings> + Send + Sync + 'static,
        ask: impl Fn(&Settings, &str, Done) + Send + Sync + 'static,
    ) -> Proxies {
        Proxies(Arc::new(Inner {
            read: Box::new(read),
            ask: Box::new(ask),
            known: Mutex::default(),
            answered: Condvar::new(),
            last: Mutex::default(),
        }))
    }

    /// Asks Windows about all hosts that a request can go to, also after a
    /// redirect: a client asks for the proxy in a function that should not
    /// wait. Takes at most [`ANSWER_LIMIT`]. A later answer is for a next
    /// request; until then the last one counts.
    pub async fn prepare(&self, hosts: impl IntoIterator<Item = &str>) {
        if let Some(settings) = (self.0.read)() {
            self.ask(&settings, hosts).await;
        }
    }

    async fn ask(&self, settings: &Settings, hosts: impl IntoIterator<Item = &str>) {
        if !settings.has_script() {
            return;
        }
        let mut names: Vec<String> = hosts
            .into_iter()
            .filter_map(|host| Url::parse(&format!("https://{host}/")).ok())
            .filter(may_use_proxy)
            .filter_map(|url| Some(url.host_str()?.to_string()))
            .collect();
        names.sort();
        names.dedup();
        if names.is_empty() {
            return;
        }
        let (inner, settings) = (self.0.clone(), settings.clone());
        let wait = move || inner.ask_for(&settings, &names);
        let _ = tokio::task::spawn_blocking(wait).await;
    }

    /// [`Proxies::prepare`], and then the proxy for each of `hosts`, in lower
    /// case. `None` is a direct connection.
    pub async fn routes(&self, hosts: &[String]) -> Vec<(String, Option<Url>)> {
        let settings = (self.0.read)().unwrap_or_default();
        self.ask(&settings, hosts.iter().map(String::as_str)).await;
        let route = |host: &String| {
            let url = Url::parse(&format!("https://{host}/")).ok()?;
            let proxy = self.0.known().proxy(&settings, &url);
            Some((url.host_str()?.to_string(), proxy))
        };
        hosts.iter().filter_map(route).collect()
    }

    /// Remembers that the proxy for `url` could not be reached by a request that
    /// was sent at `sent`. Returns whether a setup script names another one, to
    /// try now. Looks at what was aside back then: another request can have
    /// failed on the same proxy in the meantime.
    pub fn set_aside(&self, url: &Url, sent: Instant) -> bool {
        let mut known = self.0.known();
        let Some(list) = url.host_str().and_then(|h| known.list(h)) else {
            return false;
        };
        let list = list.to_vec();
        let Some(proxy) = known.first(&list, sent) else {
            return false;
        };
        known.aside.insert(proxy.clone(), Instant::now());
        known.first(&list, Instant::now()) != Some(proxy)
    }

    /// Whether Windows has a setup script that gave no answer for `url`.
    pub fn script_failed(&self, url: &Url) -> bool {
        let Some(settings) = (self.0.read)().filter(Settings::has_script) else {
            return false;
        };
        let Some(host) = url.host_str().filter(|_| may_use_proxy(url)) else {
            return false;
        };
        let known = self.0.known();
        if known.settings != settings {
            return false;
        }
        let waits = known.hosts.get(host).is_some_and(|a| a.answer.is_none());
        known.failure(host).is_some() || (waits && settings.script.is_some())
    }

    /// [`Proxies::proxy_for`] for a client that sends one request at a time, and
    /// remembers `url`: after a redirect, the error of reqwest names the first
    /// address and not the one that failed.
    pub fn proxy_to_connect(&self, url: &Url) -> Option<Url> {
        let mut last = self.0.last.lock().unwrap_or_else(|p| p.into_inner());
        *last = Some(url.clone());
        drop(last);
        self.proxy_for(url)
    }

    /// The last address that `proxy_to_connect` got.
    pub fn last_connected(&self) -> Option<Url> {
        let last = self.0.last.lock().unwrap_or_else(|p| p.into_inner());
        last.clone()
    }

    /// Waits only for a host that nobody prepared, such as one that GitHub
    /// redirects the updater to.
    pub fn proxy_for(&self, url: &Url) -> Option<Url> {
        let settings = (self.0.read)()?;
        let host = url.host_str().filter(|_| may_use_proxy(url))?;
        if settings.has_script() {
            let mut known = self.0.known();
            known.follow(&settings);
            if !known.hosts.contains_key(host) {
                drop(known);
                self.0.ask_for(&settings, &[host.to_string()]);
                known = self.0.known();
            }
            return known.proxy(&settings, url);
        }
        settings.manual_proxy(url)
    }
}

/// A proxy and a website on this PC, for the tests of both clients.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::net::SocketAddr;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpSocket, TcpStream};

    impl Proxies {
        pub fn fixed(servers: &str, exceptions: &str) -> Proxies {
            Proxies::of(Settings {
                servers: servers.into(),
                exceptions: exceptions.into(),
                ..Default::default()
            })
        }

        pub fn of(settings: Settings) -> Proxies {
            Proxies::reading(move || Some(settings.clone()))
        }

        /// Asks `read` each time.
        pub fn reading(read: impl Fn() -> Option<Settings> + Send + Sync + 'static) -> Proxies {
            Proxies::new(read, ask_in_turn)
        }

        /// Asks Windows without waiting for a turn, to see how long Perchbar
        /// itself waits.
        pub fn asking_at_once(settings: Settings) -> Proxies {
            Proxies::new(move || Some(settings.clone()), script::ask)
        }

        /// The proxy at `addr`, of one of `KINDS`.
        pub fn at(kind: &str, addr: SocketAddr) -> Proxies {
            match kind.strip_prefix("script: ") {
                Some(word) => Proxies::of(ScriptServer::says(&format!("{word} {addr}")).settings()),
                None => Proxies::fixed(&format!("{kind}{addr}"), ""),
            }
        }
    }

    /// What the proxy does after a CONNECT.
    #[derive(Clone, Copy)]
    pub enum Then {
        /// Connects to this address, whatever the client asked for.
        Join(SocketAddr),
        /// Connects to the website the client asked for.
        JoinAsked,
        /// Answers with this and hangs up.
        Say(&'static str),
    }

    /// A kind of proxy: what comes before its address in Windows, and what the
    /// first line in `heads` says when a client asks for `host:443`.
    type Kind = (&'static str, fn(&str) -> String);

    pub const KINDS: [Kind; 5] = [
        ("", |host| format!("CONNECT {host}:443 HTTP/1.1")),
        ("socks=", |host| format!("SOCKS4a {host}:443")),
        ("socks5://", |host| format!("SOCKS5 {host}:443")),
        // Named by a setup script.
        ("script: PROXY", |host| {
            format!("CONNECT {host}:443 HTTP/1.1")
        }),
        ("script: SOCKS", |host| format!("SOCKS4a {host}:443")),
    ];

    /// How many setup scripts the tests on this PC let Windows run at a time.
    const TURNS: usize = 8;

    /// One of the turns that all runs of the tests on this PC share. Windows
    /// runs the setup scripts of all programs in one service. With 80 questions
    /// at a time it took longer than [`ANSWER_LIMIT`], with 8 half a second.
    ///
    /// It is a locked file: Windows unlocks it when a test program crashes.
    pub struct Turn(#[allow(dead_code)] std::fs::File);

    impl Turn {
        fn wait() -> Turn {
            let folder = std::env::temp_dir().join("perchbar-tests");
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(60) {
                if let Some(turn) = Turn::take(&folder) {
                    return turn;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("no turn to run a setup script: does a test program hang?");
        }

        /// None if all turns are taken.
        pub fn take(folder: &std::path::Path) -> Option<Turn> {
            std::fs::create_dir_all(folder).unwrap();
            (0..TURNS).find_map(|n| {
                let path = folder.join(format!("script-turn-{n}"));
                let file = std::fs::File::create(path).unwrap();
                file.try_lock().ok().map(|()| Turn(file))
            })
        }
    }

    /// [`script::ask`], after waiting for a turn. Perchbar starts to count its 3
    /// seconds when this returns, so they are only for Windows and Perchbar.
    pub fn ask_in_turn(settings: &Settings, host: &str, done: Done) {
        let turn = Turn::wait();
        let done = move |answer| {
            drop(turn);
            done(answer);
        };
        script::ask(settings, host, Box::new(done));
    }

    /// Offers a setup script to Windows until the tests end. It has threads of
    /// its own, so that a test may wait for it without letting tokio go on.
    pub struct ScriptServer {
        addr: SocketAddr,
        name: String,
    }

    impl ScriptServer {
        /// A script that gives this answer for every host.
        pub fn says(answer: &str) -> ScriptServer {
            let script = format!("function FindProxyForURL(url, host) {{ return '{answer}'; }}");
            ScriptServer::start(&script)
        }

        pub fn start(script: &str) -> ScriptServer {
            ScriptServer::answering("200 OK", script, Duration::ZERO)
        }

        pub fn answering(status: &str, script: &str, after: Duration) -> ScriptServer {
            use std::io::{Read, Write};

            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let kind = "application/x-ns-proxy-autoconfig";
            let answer = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{script}",
                script.len()
            );
            std::thread::spawn(move || {
                for client in listener.incoming() {
                    let answer = answer.clone();
                    std::thread::spawn(move || {
                        let mut client = client?;
                        let _ = client.read(&mut [0; 4096])?;
                        std::thread::sleep(after);
                        client.write_all(answer.as_bytes())
                    });
                }
            });
            let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
            ScriptServer {
                addr,
                name: format!("{}-{now}", std::process::id()),
            }
        }

        /// Windows remembers a script by its address, for all programs. Ports
        /// come back after a while, so each server has a path of its own.
        pub fn settings(&self) -> Settings {
            Settings {
                script: Some(format!("http://{}/{}.pac", self.addr, self.name)),
                ..Default::default()
            }
        }
    }

    /// The next connection from Perchbar itself. Other programs on the PC also
    /// try open local ports; those are hung up on. They are told apart by their
    /// process, not by what they ask, so that a request Perchbar should not have
    /// sent still counts. A connection without a known owner counts too.
    pub async fn accept(listener: &TcpListener) -> std::io::Result<TcpStream> {
        loop {
            let (client, from) = listener.accept().await?;
            let owner = owner_of(from, client.local_addr()?);
            if owner.is_none_or(|id| id == std::process::id()) {
                return Ok(client);
            }
        }
    }

    /// The process that opened the connection `from` one local address `to`
    /// another. `None` if Windows does not know, as when it is already closed.
    fn owner_of(from: SocketAddr, to: SocketAddr) -> Option<u32> {
        use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
        use windows::Win32::NetworkManagement::IpHelper::*;
        use windows::Win32::Networking::WinSock::AF_INET;

        // Of u32, as the rows need that alignment.
        let mut table: Vec<u32> = Vec::new();
        loop {
            let mut size = size_of_val(&table[..]) as u32;
            // SAFETY: `size` is how many bytes Windows may write to `table`.
            let code = unsafe {
                GetExtendedTcpTable(
                    Some(table.as_mut_ptr().cast()),
                    &mut size,
                    false,
                    AF_INET.0.into(),
                    TCP_TABLE_OWNER_PID_ALL,
                    0,
                )
            };
            if code == NO_ERROR.0 {
                break;
            }
            assert_eq!(code, ERROR_INSUFFICIENT_BUFFER.0, "the list of connections");
            // With room for connections that are made meanwhile.
            table.resize(size as usize / 4 + 256, 0);
        }
        // How many rows there are, then the rows.
        let (count, rows) = table.split_first()?;
        let row_len = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
        let is = |addr: SocketAddr, ip: u32, port: u32| {
            addr == SocketAddr::from((ip.to_ne_bytes(), u16::from_be(port as u16)))
        };
        // SAFETY: each chunk is one row, which is made of u32 only.
        let read = |row: &[u32]| unsafe { row.as_ptr().cast::<MIB_TCPROW_OWNER_PID>().read() };
        rows.chunks_exact(row_len)
            .take(*count as usize)
            .map(read)
            .find(|r| {
                is(from, r.dwLocalAddr, r.dwLocalPort) && is(to, r.dwRemoteAddr, r.dwRemotePort)
            })
            .map(|r| r.dwOwningPid)
            // 0 is for connections that nobody owns any more.
            .filter(|id| *id != 0)
    }

    /// Speaks HTTP, SOCKS 4a and SOCKS 5: the first byte tells which.
    pub struct TestProxy {
        pub addr: SocketAddr,
        /// Everything clients sent before the tunnel was open. For SOCKS a
        /// line that says what was asked, then the bytes.
        pub heads: Arc<Mutex<Vec<String>>>,
        /// The first byte each client sent through the tunnel.
        pub first_bytes: Arc<Mutex<Vec<u8>>>,
    }

    impl TestProxy {
        pub async fn start(then: Then) -> TestProxy {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let proxy = TestProxy {
                addr: listener.local_addr().unwrap(),
                heads: Arc::default(),
                first_bytes: Arc::default(),
            };
            let (heads, first) = (proxy.heads.clone(), proxy.first_bytes.clone());
            tokio::spawn(async move {
                while let Ok(client) = accept(&listener).await {
                    let (heads, first) = (heads.clone(), first.clone());
                    tokio::spawn(async move {
                        let _ = tunnel(client, then, &heads, &first).await;
                    });
                }
            });
            proxy
        }

        pub fn proxies(&self) -> Proxies {
            self.proxies_as("")
        }

        /// `kind` is the name of one of `KINDS`.
        pub fn proxies_as(&self, kind: &str) -> Proxies {
            Proxies::at(kind, self.addr)
        }

        /// The first line of each request to the proxy.
        pub fn asked(&self) -> Vec<String> {
            let heads = self.heads.lock().unwrap();
            let line = |h: &String| h.lines().next().unwrap_or_default().to_string();
            heads.iter().map(line).collect()
        }
    }

    async fn tunnel(
        mut client: TcpStream,
        then: Then,
        heads: &Mutex<Vec<String>>,
        first_bytes: &Mutex<Vec<u8>>,
    ) -> std::io::Result<()> {
        let mut version = [0];
        client.peek(&mut version).await?;
        let (head, opened) = match version[0] {
            4 => read_socks4(&mut client).await?,
            5 => read_socks5(&mut client).await?,
            _ => {
                let head = read_head(&mut client).await?;
                (head, &b"HTTP/1.1 200 OK\r\n\r\n"[..])
            }
        };
        heads.lock().unwrap().push(head.clone());
        let asked = head.split_whitespace().nth(1).unwrap_or_default();
        let mut site = match then {
            Then::Join(addr) => TcpStream::connect(addr).await?,
            Then::JoinAsked => TcpStream::connect(asked).await?,
            Then::Say(answer) => return client.write_all(answer.as_bytes()).await,
        };
        client.write_all(opened).await?;
        let first = client.read_u8().await?;
        first_bytes.lock().unwrap().push(first);
        site.write_u8(first).await?;
        tokio::io::copy_bidirectional(&mut client, &mut site).await?;
        Ok(())
    }

    /// What was asked, and the answer that opens the tunnel.
    type Asked = std::io::Result<(String, &'static [u8])>;

    async fn read_socks4(client: &mut TcpStream) -> Asked {
        // Version, command, port, address and an empty user name.
        let mut sent = vec![0; 9];
        client.read_exact(&mut sent).await?;
        let port = u16::from_be_bytes([sent[2], sent[3]]);
        let asked = match sent[4..8] {
            // Not an address: the host name follows.
            [0, 0, 0, _] => {
                let start = sent.len();
                while sent.len() == start || !sent.ends_with(&[0]) {
                    sent.push(client.read_u8().await?);
                }
                let name = String::from_utf8_lossy(&sent[start..sent.len() - 1]);
                format!("SOCKS4a {name}:{port}")
            }
            _ => format!("SOCKS4 {:?}:{port}", &sent[4..8]),
        };
        let head = format!("{asked}\n{}", sent.escape_ascii());
        Ok((head, &[0, 90, 0, 0, 0, 0, 0, 0]))
    }

    async fn read_socks5(client: &mut TcpStream) -> Asked {
        // Version and the ways to sign in; the answer picks "none".
        let mut sent = vec![0; 2];
        client.read_exact(&mut sent).await?;
        for _ in 0..sent[1] {
            sent.push(client.read_u8().await?);
        }
        client.write_all(&[5, 0]).await?;
        // Version, command, nothing, kind of address and its first byte.
        let mut request = [0; 5];
        client.read_exact(&mut request).await?;
        sent.extend(request);
        let (is_name, left) = match request[3] {
            1 => (false, 3),
            3 => (true, usize::from(request[4])),
            _ => (false, 15),
        };
        let mut rest = vec![0; left + 2];
        client.read_exact(&mut rest).await?;
        sent.extend(&rest);
        let port = u16::from_be_bytes([rest[left], rest[left + 1]]);
        let asked = match is_name {
            true => format!("SOCKS5 {}:{port}", String::from_utf8_lossy(&rest[..left])),
            false => format!("SOCKS5 an address:{port}"),
        };
        let head = format!("{asked}\n{}", sent.escape_ascii());
        Ok((head, &[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]))
    }

    async fn read_head(from: &mut (impl AsyncRead + Unpin)) -> std::io::Result<String> {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(from.read_u8().await?);
        }
        Ok(String::from_utf8_lossy(&head).into_owned())
    }

    /// A website over https, with a certificate for `names`.
    pub struct TestSite {
        pub addr: SocketAddr,
        /// The certificate to trust, as DER.
        pub cert: Vec<u8>,
    }

    impl TestSite {
        /// Answers every request with `answer`.
        pub async fn start(names: &[&str], answer: &'static str) -> TestSite {
            use tokio_rustls::rustls::{crypto::ring, pki_types::PrivateKeyDer, ServerConfig};

            let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
            let made = rcgen::generate_simple_self_signed(names).unwrap();
            let key = PrivateKeyDer::try_from(made.signing_key.serialize_der()).unwrap();
            let config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![made.cert.der().clone()], key)
                .unwrap();
            let tls = tokio_rustls::TlsAcceptor::from(Arc::new(config));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let site = TestSite {
                addr: listener.local_addr().unwrap(),
                cert: made.cert.der().to_vec(),
            };
            tokio::spawn(async move {
                while let Ok((client, _)) = listener.accept().await {
                    let tls = tls.clone();
                    tokio::spawn(answer_all(client, tls, answer));
                }
            });
            site
        }
    }

    /// Keeps the connection open, as websites do.
    async fn answer_all(
        client: TcpStream,
        tls: tokio_rustls::TlsAcceptor,
        answer: &str,
    ) -> std::io::Result<()> {
        let mut client = tls.accept(client).await?;
        loop {
            read_head(&mut client).await?;
            client.write_all(answer.as_bytes()).await?;
        }
    }

    /// A local address where nothing listens. The port stays taken until the
    /// tests end: Windows could give a free one to another program, or to the
    /// very connection that a test makes to it.
    pub async fn closed_port() -> SocketAddr {
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = socket.local_addr().unwrap();
        std::mem::forget(socket);
        addr
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proxy(servers: &str, exceptions: &str, url: &str) -> Option<String> {
        let settings = Settings {
            servers: servers.into(),
            exceptions: exceptions.into(),
            ..Default::default()
        };
        let proxy = settings.manual_proxy(&Url::parse(url).unwrap());
        proxy.map(|p| p.to_string())
    }

    #[test]
    fn https_goes_through_the_proxy_set_for_it() {
        let site = "https://api.example.com/";
        for (servers, expected) in [
            ("proxy:8080", Some("http://proxy:8080/")),
            ("http://proxy:8080", Some("http://proxy:8080/")),
            ("10.0.0.1:3128", Some("http://10.0.0.1:3128/")),
            ("http=a:80;https=b:81", Some("http://b:81/")),
            ("HTTPS=b:81 http=a:80", Some("http://b:81/")),
            ("a:80;https=b:81", Some("http://b:81/")),
            // SOCKS, where the proxy looks up the name.
            ("ftp=a:21;socks=b:1080", Some("socks4a://b:1080")),
            ("SOCKS=b", Some("socks4a://b")),
            ("socks://b:1080", Some("socks4a://b:1080")),
            ("socks4://b:1080", Some("socks4a://b:1080")),
            ("socks=socks5://b:1080", Some("socks5h://b:1080")),
            ("https=socks5://b:1080", Some("socks5h://b:1080")),
            ("SOCKS5://b:1080", Some("socks5h://b:1080")),
            // SOCKS comes last.
            ("socks=c:1080;a:82", Some("http://a:82/")),
            ("socks=c:1080;https=b:81;a:80", Some("http://b:81/")),
            // Nothing Perchbar can use for https.
            ("", None),
            ("http=a:80", None),
            ("http=a:80;socks=", None),
            ("https=ftp://b:21", None),
        ] {
            assert_eq!(proxy(servers, "", site).as_deref(), expected, "{servers}");
        }
        assert_eq!(proxy("proxy:8080", "", "http://api.example.com/"), None);
    }

    #[test]
    fn exceptions_count_for_socks_too() {
        let site = "https://api.example.com/";
        assert_eq!(proxy("socks=p:1", "*.example.com", site), None);
        assert_eq!(proxy("socks=p:1", "", "https://localhost/"), None);
    }

    #[test]
    fn a_proxy_in_the_environment_comes_first() {
        let windows = |name: &'static str, value: &'static str| {
            Proxies::unless_in(|n| (n == name).then(|| value.into())).is_some()
        };
        assert!(!windows("HTTPS_PROXY", "http://proxy:1"));
        assert!(!windows("ALL_PROXY", "socks5h://proxy:1"));
        assert!(windows("HTTPS_PROXY", ""));
        assert!(windows("OTHER", "http://proxy:1"));
    }

    #[test]
    fn exceptions_do_not_go_through_the_proxy() {
        let direct = |exceptions: &str, url: &str| proxy("p:1", exceptions, url).is_none();
        for (exceptions, url) in [
            ("api.example.com", "https://API.example.com/"),
            ("other.com; *.example.com", "https://api.example.com/"),
            ("other.com *.example.com", "https://api.example.com/"),
            ("*example*", "https://api.example.com/"),
            ("https://api.example.com", "https://api.example.com/"),
            ("api.example.com:443", "https://api.example.com/"),
            ("10.*", "https://10.1.2.3/"),
            ("[fe80::1]", "https://[fe80::1]/"),
            ("<local>", "https://intranet/"),
            ("*", "https://api.example.com/"),
            // This PC, without any exception.
            ("", "https://localhost/"),
            ("", "https://127.0.0.1/"),
            ("", "https://[::1]/"),
        ] {
            assert!(direct(exceptions, url), "{exceptions:?} {url}");
        }
        for (exceptions, url) in [
            ("", "https://api.example.com/"),
            ("example.com", "https://api.example.com/"),
            ("*.example.com", "https://example.com/"),
            ("*.example.com", "https://api.example.com.evil.com/"),
            ("http://api.example.com", "https://api.example.com/"),
            ("api.example.com:8443", "https://api.example.com/"),
            ("<local>", "https://api.example.com/"),
            ("<local>", "https://[fe80::1]/"),
            ("10.*", "https://110.1.2.3/"),
            ("a*a", "https://a/"),
        ] {
            assert!(!direct(exceptions, url), "{exceptions:?} {url}");
        }
    }

    /// Set for the test program that `a_crash_gives_the_turns_back` starts.
    const TURNS_IN: &str = "PERCHBAR_TEST_TURNS_IN";

    #[test]
    fn a_crash_gives_the_turns_back() {
        use std::io::Read;
        use std::os::windows::process::CommandExt;

        let take_all = |folder: &std::path::Path| -> Vec<_> {
            std::iter::from_fn(|| testing::Turn::take(folder)).collect()
        };
        if let Some(folder) = std::env::var_os(TURNS_IN) {
            let _turns = take_all(folder.as_ref());
            eprintln!("taken");
            std::thread::sleep(Duration::from_secs(60));
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        let mut other = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("proxy::tests::a_crash_gives_the_turns_back")
            .env(TURNS_IN, folder.path())
            .creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = [0; 5];
        let read = other.stderr.take().unwrap().read_exact(&mut said);
        let left = take_all(folder.path()).len();
        other.kill().unwrap();
        other.wait().unwrap();
        read.unwrap();
        assert_eq!((&said, left), (b"taken", 0));
        // Windows may need a moment to unlock the files.
        let begin = Instant::now();
        while take_all(folder.path()).is_empty() {
            assert!(begin.elapsed() < Duration::from_secs(10), "still taken");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Settings with a script, a manual proxy and an exception.
    fn everything() -> Settings {
        Settings {
            detect: true,
            script: Some("http://script/".into()),
            servers: "manual:1".into(),
            exceptions: "b.example.com".into(),
        }
    }

    /// Answers with `answer` at once, whatever the host.
    fn answering(settings: Settings, answer: Answer) -> Proxies {
        Proxies::new(
            move || Some(settings.clone()),
            move |_, _, done| done(answer.clone()),
        )
    }

    fn list(proxies: &[&str]) -> Answer {
        let url = |p: &&str| (*p != "direct").then(|| Url::parse(p).unwrap());
        Ok(proxies.iter().map(url).collect())
    }

    fn pick(proxies: &Proxies, url: &str) -> Option<String> {
        let proxy = proxies.proxy_for(&Url::parse(url).unwrap());
        proxy.map(|p| p.to_string())
    }

    const A: &str = "https://a.example.com/";
    const B: &str = "https://b.example.com/";

    #[test]
    fn a_script_comes_before_the_manual_proxy() {
        let proxies = answering(everything(), list(&["http://p:2"]));
        assert_eq!(pick(&proxies, A).as_deref(), Some("http://p:2/"));
        // The exceptions are for the manual proxy only.
        assert_eq!(pick(&proxies, B).as_deref(), Some("http://p:2/"));
        let proxies = answering(everything(), list(&["direct"]));
        assert_eq!(pick(&proxies, A), None);
    }

    #[test]
    fn this_pc_never_goes_through_a_proxy_from_a_script() {
        let proxies = answering(everything(), list(&["http://p:2"]));
        for url in [
            "https://localhost/",
            "https://127.0.0.1/",
            "https://[::1]/",
            "http://a.example.com/",
        ] {
            assert_eq!(pick(&proxies, url), None, "{url}");
        }
    }

    #[test]
    fn without_a_usable_script_the_manual_proxy_is_used_then_none() {
        for failure in [Failure::NothingFound, Failure::NotFetched] {
            let proxies = answering(everything(), Err(failure.clone()));
            assert_eq!(pick(&proxies, A).as_deref(), Some("http://manual:1/"));
            assert_eq!(pick(&proxies, B), None);
            let only_script = Settings {
                servers: String::new(),
                ..everything()
            };
            assert_eq!(pick(&answering(only_script, Err(failure)), A), None);
        }
    }

    #[test]
    fn a_failed_script_is_told_apart_from_nothing_to_find() {
        let a = Url::parse(A).unwrap();
        let failed = |settings, answer| {
            let proxies = answering(settings, answer);
            proxies.proxy_for(&a);
            proxies.script_failed(&a)
        };
        let detect = Settings {
            script: None,
            ..everything()
        };
        assert!(failed(everything(), Err(Failure::NothingFound)));
        assert!(failed(detect.clone(), Err(Failure::Windows(12166))));
        assert!(!failed(detect.clone(), Err(Failure::NothingFound)));
        assert!(!failed(detect.clone(), Err(Failure::NotFetched)));
        assert!(!failed(detect, list(&["direct"])));
        assert!(!failed(everything(), list(&["direct"])));
        let manual = Settings {
            servers: "p:1".into(),
            ..Default::default()
        };
        assert!(!failed(manual, Err(Failure::NothingFound)));
    }

    /// Questions that wait for the test to answer them.
    type Questions = Arc<Mutex<Vec<(String, Done)>>>;

    fn waiting(settings: &Arc<Mutex<Settings>>) -> (Proxies, Questions) {
        let (settings, questions) = (settings.clone(), Questions::default());
        let asked = questions.clone();
        let proxies = Proxies::new(
            move || Some(settings.lock().unwrap().clone()),
            move |_, host, done| asked.lock().unwrap().push((host.into(), done)),
        );
        (proxies, questions)
    }

    #[tokio::test]
    async fn a_late_answer_is_for_the_next_request() {
        let settings = Arc::new(Mutex::new(everything()));
        let (proxies, questions) = waiting(&settings);
        let started = Instant::now();
        let both = ["a.example.com", "b.example.com"];
        proxies.prepare(both).await;
        // All hosts share the 3 seconds.
        let waited = started.elapsed().as_millis();
        assert!((2_900..4_500).contains(&waited), "{waited}");
        // It does not wait again.
        assert_eq!(pick(&proxies, A).as_deref(), Some("http://manual:1/"));
        assert!(started.elapsed().as_millis() < 4_500);
        // The same questions are not asked twice.
        let asked: Vec<_> = questions.lock().unwrap().drain(..).collect();
        assert_eq!(asked.len(), 2);
        for (_, done) in asked {
            done(list(&["http://p:2"]));
        }
        assert_eq!(pick(&proxies, A).as_deref(), Some("http://p:2/"));

        // The next request asks again, and has the last answer meanwhile.
        let next = proxies.clone();
        let next = tokio::spawn(async move { next.prepare(both).await });
        while questions.lock().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(pick(&proxies, A).as_deref(), Some("http://p:2/"));
        for (_, done) in questions.lock().unwrap().drain(..) {
            done(list(&["http://p:3"]));
        }
        next.await.unwrap();
        assert_eq!(pick(&proxies, A).as_deref(), Some("http://p:3/"));
    }

    /// The settings can change while Perchbar waits for the answers.
    #[tokio::test]
    async fn all_hosts_of_a_request_wait_once() {
        use std::sync::atomic::{AtomicU32, Ordering};

        let count = AtomicU32::new(0);
        let read = move || {
            let n = count.fetch_add(1, Ordering::Relaxed);
            Some(Settings {
                script: Some(format!("http://pac.example/{n}")),
                ..everything()
            })
        };
        let proxies = Proxies::new(read, |_, _, _| {});
        let started = Instant::now();
        let hosts = ["A.example.com", "b.example.com"].map(String::from);
        let routes = proxies.routes(&hosts).await;
        let waited = started.elapsed().as_millis();
        assert!((2_900..4_500).contains(&waited), "{waited}");
        let manual = Url::parse("http://manual:1").ok();
        // The second host is an exception.
        let expected = [("a.example.com", manual), ("b.example.com", None)];
        assert_eq!(
            routes,
            expected.map(|(host, proxy)| (host.to_string(), proxy))
        );
    }

    /// Without this, a request went direct although both scripts name a proxy.
    #[tokio::test]
    async fn a_change_while_waiting_gives_the_answer_for_the_new_settings() {
        let with = |script: &str| Settings {
            script: Some(script.into()),
            ..Default::default()
        };
        let settings = Arc::new(Mutex::new(with("http://pac.example/1")));
        let (proxies, questions) = waiting(&settings);
        let first = proxies.clone();
        let first = tokio::task::spawn_blocking(move || pick(&first, A));
        while questions.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        *settings.lock().unwrap() = with("http://pac.example/2");
        let second = proxies.clone();
        let second = tokio::task::spawn_blocking(move || pick(&second, A));
        while questions.lock().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The first request still waits when its settings are gone, until the
        // answer for the new ones wakes it.
        let (_, done) = questions.lock().unwrap().pop().unwrap();
        done(list(&["http://new:2"]));
        assert_eq!(second.await.unwrap().as_deref(), Some("http://new:2/"));
        assert_eq!(first.await.unwrap().as_deref(), Some("http://new:2/"));
    }

    #[test]
    fn a_script_that_stops_working_is_logged_once() {
        let mut known = Known::default();
        known.follow(&everything());
        let failed = || Err(Failure::NotFetched);
        let works = || list(&["direct"]);
        assert_eq!(known.store("a", works()), None);
        assert!(known
            .store("a", failed())
            .unwrap()
            .contains("cannot be fetched"));
        assert_eq!(known.store("a", failed()), None);
        assert_eq!(known.store("b", failed()), None);
        assert_eq!(known.store("a", works()), None, "b still fails");
        assert!(known.store("b", works()).unwrap().contains("works again"));
        assert_eq!(known.store("b", works()), None);
    }

    #[test]
    fn nothing_to_detect_is_not_logged() {
        let mut known = Known::default();
        let detect = Settings {
            detect: true,
            ..Default::default()
        };
        known.follow(&detect);
        assert_eq!(known.store("a", Err(Failure::NothingFound)), None);
    }

    #[test]
    fn a_change_of_the_settings_drops_the_answers() {
        let settings = Arc::new(Mutex::new(everything()));
        let (proxies, questions) = waiting(&settings);
        let ask = |proxies: &Proxies| {
            let proxies = proxies.clone();
            std::thread::spawn(move || pick(&proxies, A))
        };
        let question = || {
            for _ in 0..400 {
                if let Some((_, done)) = questions.lock().unwrap().pop() {
                    return done;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("no question");
        };
        let old = ask(&proxies);
        let old_question = question();
        settings.lock().unwrap().script = Some("http://other/".into());
        let new = ask(&proxies);
        let new_question = question();
        // An answer under the old settings no longer counts.
        old_question(list(&["http://old:1"]));
        new_question(list(&["http://new:1"]));
        assert_eq!(new.join().unwrap().as_deref(), Some("http://new:1/"));
        let _ = old.join();
        assert_eq!(pick(&proxies, A).as_deref(), Some("http://new:1/"));
    }

    #[test]
    fn a_proxy_that_cannot_be_reached_goes_to_the_end_of_the_list() {
        let a = Url::parse(A).unwrap();
        let [p, q] = ["http://p:1", "http://q:1"].map(|u| Url::parse(u).unwrap());
        let proxies = answering(everything(), list(&["http://p:1", "http://q:1"]));
        assert_eq!(proxies.proxy_for(&a), Some(p.clone()));
        // Two requests that were sent at the same time.
        let sent = Instant::now();
        std::thread::sleep(Duration::from_millis(5));
        for _ in 0..2 {
            assert!(proxies.set_aside(&a, sent), "there is another one");
            assert_eq!(proxies.proxy_for(&a), Some(q.clone()));
        }
        // With both aside the first is tried again.
        std::thread::sleep(Duration::from_millis(5));
        assert!(proxies.set_aside(&a, Instant::now()));
        assert_eq!(proxies.proxy_for(&a), Some(p.clone()));

        let one = answering(everything(), list(&["http://p:1"]));
        assert_eq!(one.proxy_for(&a), Some(p.clone()));
        assert!(!one.set_aside(&a, Instant::now()), "there is no other");
        let manual = Proxies::fixed("p:1", "");
        assert!(!manual.set_aside(&a, Instant::now()));
    }
}
