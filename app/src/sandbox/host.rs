//! Host functions exposed to widget code: storage, log and time.
//!
//! Each is installed as a hidden `__host_*` global that `prelude.js` captures
//! and deletes before widget code runs. Values cross the boundary as JSON text.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, Offset, TimeZone, Timelike};
use rquickjs::{Ctx, Exception, Function};
use serde_json::{json, Map, Value};

use super::{permissions, HttpClient, HttpError, HttpFuture, HttpRequest, HttpResponse};
use crate::logbook::{LogBook, LogLevel};
use crate::proxy::{no_connection, Proxies};
use crate::secrets::Redactor;

/// Maximum serialized size of one instance's storage object.
pub const STORAGE_MAX_BYTES: usize = 64 * 1024;

/// Largest response body a widget can receive.
pub const RESPONSE_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Windows checks the certificate of a website on the thread of the request. The
/// first time it can look up online whether the certificate was withdrawn, or
/// get a missing root. This timeout cannot interrupt that, and a server that
/// does not answer made it take 5 to 8 seconds.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

tokio::task_local! {
    /// The hosts allowed for the request being sent on this task. The redirect
    /// policy runs inside the polling task, so it reads the list from here.
    /// Unset means nothing is allowed.
    static ALLOWED_HOSTS: Vec<String>;
    /// Where the request being sent on this task was redirected to last. If it
    /// was, a server has answered it.
    static REDIRECTED: RefCell<Option<url::Url>>;
}

/// The real HTTPS client: rustls, a 10 s timeout, a 2 MB body cap, and a
/// redirect policy that re-checks the allow-list on every hop (max 5).
pub struct ReqwestClient {
    make: Box<dyn Fn() -> reqwest::Client + Send + Sync>,
    open: Mutex<Open>,
    proxies: Option<Proxies>,
}

/// A client with its open connections.
struct Open {
    client: reqwest::Client,
    /// The proxy for each host it was used for, `None` for a direct connection.
    routes: HashMap<String, Option<url::Url>>,
}

impl Open {
    fn new(client: reqwest::Client) -> Open {
        let routes = HashMap::new();
        Open { client, routes }
    }
}

impl ReqwestClient {
    pub fn new() -> Self {
        Self::build(Proxies::windows(), |client| client)
    }

    /// `configure` is for tests, which trust a certificate of their own.
    fn build(
        proxies: Option<Proxies>,
        configure: impl Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder + Send + Sync + 'static,
    ) -> Self {
        // Fails when there is one already, which is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let for_client = proxies.clone();
        let make = move || configure(Self::builder(for_client.clone())).build();
        let make = move || make().expect("http client configuration is valid");
        ReqwestClient {
            open: Mutex::new(Open::new(make())),
            make: Box::new(make),
            proxies,
        }
    }

    fn builder(proxies: Option<Proxies>) -> reqwest::ClientBuilder {
        let policy = reqwest::redirect::Policy::custom(|attempt| {
            let _ = REDIRECTED.try_with(|r| r.replace(Some(attempt.url().clone())));
            let mut chain = attempt.previous().to_vec();
            chain.push(attempt.url().clone());
            if policy_decision(&chain) {
                attempt.follow()
            } else {
                attempt.error("Perchbar: redirect blocked")
            }
        });
        let mut builder = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .user_agent(concat!("Perchbar/", env!("CARGO_PKG_VERSION")))
            .redirect(policy)
            // Never leak a previous URL (or its query string) via Referer.
            .referer(false);
        if let Some(proxies) = proxies {
            // The website is still checked: the proxy gets a CONNECT with its
            // name, and TLS runs from here to the website.
            let proxy = reqwest::Proxy::custom(move |url| proxies.proxy_for(url));
            builder = builder.proxy(proxy);
        }
        builder
    }

    /// The client for a request that can go to `hosts`. It is a new one when one
    /// of them has another proxy than before: an open connection does not ask for
    /// the proxy again, and a widget that runs often never lets it close.
    async fn client(&self, hosts: &[String]) -> reqwest::Client {
        let now = match &self.proxies {
            Some(proxies) => proxies.routes(hosts).await,
            None => Vec::new(),
        };
        let mut open = self.open.lock().unwrap_or_else(|p| p.into_inner());
        let changed = |(host, proxy): &(String, Option<url::Url>)| {
            open.routes.get(host).is_some_and(|old| old != proxy)
        };
        if now.iter().any(changed) {
            *open = Open::new((self.make)());
        }
        open.routes.extend(now);
        open.client.clone()
    }

    /// If a setup script names several proxies and the first cannot be reached,
    /// it tries once more with the next: nothing was sent.
    async fn send_request(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, HttpError> {
        let proxies = self.proxies.as_ref();
        let again = request.try_clone();
        let sent = Instant::now();
        let e = match request.send().await {
            Ok(resp) => return Ok(resp),
            Err(e) => e,
        };
        let error = send_error(&e, proxies);
        if e.is_connect() && no_connection(&e) {
            let next = failed_url(&e).zip(proxies);
            let next = next.is_some_and(|(url, p)| p.set_aside(&url, sent));
            if let Some(again) = again.filter(|_| next && !redirected()) {
                return again.send().await.map_err(|e| send_error(&e, proxies));
            }
        }
        Err(error)
    }

    async fn fetch(&self, req: HttpRequest) -> Result<HttpResponse, HttpError> {
        let method = reqwest::Method::from_bytes(req.method.as_bytes())
            .map_err(|_| HttpError::Other(format!("invalid method {:?}", req.method)))?;
        let client = self.client(&req.allowed_hosts).await;
        let mut builder = client.request(method, &req.url);
        for (name, value) in &req.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = req.body {
            builder = builder.body(body);
        }
        let mut resp = self.send_request(builder).await?;
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string())))
            .collect();
        let mut body = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| HttpError::Other(describe(&e)))?
        {
            if body.len() + chunk.len() > RESPONSE_MAX_BYTES {
                return Err(HttpError::Other(format!(
                    "response larger than {RESPONSE_MAX_BYTES} bytes"
                )));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(HttpResponse {
            status,
            headers,
            body: String::from_utf8_lossy(&body).into_owned(),
        })
    }
}

/// Whether the request on this task was redirected. True outside any scope.
fn redirected() -> bool {
    REDIRECTED
        .try_with(|r| r.borrow().is_some())
        .unwrap_or(true)
}

/// The address that could not be reached: the error itself names the first one,
/// also after a redirect.
fn failed_url(e: &reqwest::Error) -> Option<url::Url> {
    let redirect = REDIRECTED.try_with(|r| r.borrow().clone()).ok().flatten();
    redirect.or(e.url().cloned())
}

/// Offline only when no connection was made at all. `is_connect` alone is too
/// wide, because it includes a TLS handshake that a server broke off.
fn send_error(e: &reqwest::Error, proxies: Option<&Proxies>) -> HttpError {
    let no_connection = no_connection(e);
    let url = failed_url(e).filter(|_| e.is_connect());
    let asked = url.as_ref().zip(proxies);
    let through_proxy = asked.is_some_and(|(url, p)| p.proxy_for(url).is_some());
    // Without the proxy's address: a widget has no need to know it.
    let text = match (through_proxy, no_connection) {
        (true, true) => format!("cannot reach the proxy set in Windows: {}", describe(e)),
        (true, false) => format!("through the proxy set in Windows: {}", describe(e)),
        (false, _) => describe(e),
    };
    let text = match asked.is_some_and(|(url, p)| p.script_failed(url)) {
        true => format!("the proxy setup script set in Windows could not be used; {text}"),
        false => text,
    };
    if e.is_connect() && no_connection && !redirected() {
        HttpError::Offline(text)
    } else {
        HttpError::Other(text)
    }
}

/// Whether a redirect chain may continue, using the allow-list scoped to the
/// current request. Outside any scope nothing is allowed.
fn policy_decision(chain: &[url::Url]) -> bool {
    let allowed = ALLOWED_HOSTS.try_with(Clone::clone).unwrap_or_default();
    permissions::redirect_allowed(chain, &allowed)
}

impl Default for ReqwestClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpClient for ReqwestClient {
    fn send(&self, req: HttpRequest) -> HttpFuture<'_> {
        let allowed = req.allowed_hosts.clone();
        let fetch = REDIRECTED.scope(RefCell::default(), self.fetch(req));
        Box::pin(ALLOWED_HOSTS.scope(allowed, fetch))
    }
}

/// An error message that includes the cause chain (reqwest hides redirect and
/// TLS causes behind a generic top-level message).
pub(crate) fn describe(e: &(dyn std::error::Error + 'static)) -> String {
    let mut msg = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        msg.push_str(": ");
        msg.push_str(&cause.to_string());
        source = cause.source();
    }
    msg
}

/// Each log message is cut to this many bytes.
pub const LOG_MESSAGE_MAX_BYTES: usize = 1024;
/// Log calls beyond this many per run are dropped.
pub const LOG_MAX_CALLS: usize = 200;

/// Caps widget logging per run so a noisy widget cannot flood the log.
#[derive(Debug, Default)]
pub struct LogLimiter {
    calls: usize,
}

impl LogLimiter {
    /// The text to log for this call, or `None` if it must be dropped.
    pub fn admit(&mut self, msg: &str) -> Option<String> {
        self.calls += 1;
        match self.calls {
            n if n <= LOG_MAX_CALLS => Some(truncate_to_boundary(
                &without_controls(msg),
                LOG_MESSAGE_MAX_BYTES,
            )),
            n if n == LOG_MAX_CALLS + 1 => Some("log limit reached".to_string()),
            _ => None,
        }
    }
}

/// Replaces every control character (C0, DEL and C1, so CR, LF and ESC
/// too) with a space, so widget text cannot forge log lines or send
/// terminal escapes.
pub fn without_controls(msg: &str) -> String {
    msg.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn truncate_to_boundary(msg: &str, max: usize) -> String {
    if msg.len() <= max {
        return msg.to_string();
    }
    let mut end = max;
    while !msg.is_char_boundary(end) {
        end -= 1;
    }
    msg[..end].to_string()
}

/// The log book level for a `__host_log` level name from the prelude.
fn log_level(name: &str) -> LogLevel {
    match name {
        "warn" => LogLevel::Warn,
        "error" => LogLevel::Error,
        _ => LogLevel::Info,
    }
}

/// One instance's persisted key/value store (a single JSON object on disk).
#[derive(Debug)]
pub struct Storage {
    path: PathBuf,
    values: Map<String, Value>,
    dirty: bool,
}

impl Storage {
    /// Loads `path`; a missing or unreadable file starts empty.
    pub fn load(path: PathBuf) -> Storage {
        let values = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                log::warn!("ignoring corrupt storage {}: {e}", path.display());
                Map::new()
            }),
            Err(_) => Map::new(),
        };
        Storage {
            path,
            values,
            dirty: false,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    /// Stores `value`, rejecting it if the whole object would exceed the cap.
    pub fn set(&mut self, key: String, value: Value) -> Result<(), String> {
        let previous = self.values.insert(key.clone(), value);
        let size = serde_json::to_vec(&self.values).map_or(usize::MAX, |v| v.len());
        if size > STORAGE_MAX_BYTES {
            match previous {
                Some(p) => self.values.insert(key, p),
                None => self.values.remove(&key),
            };
            return Err(format!(
                "storage limit exceeded ({size} > {STORAGE_MAX_BYTES} bytes)"
            ));
        }
        self.dirty = true;
        Ok(())
    }

    /// Writes the store (tmp file + rename) if anything changed.
    pub fn save_if_dirty(&mut self) -> std::io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        write_atomic(&self.path, &serde_json::to_vec(&self.values)?)?;
        self.dirty = false;
        Ok(())
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// `time.now(tz?)` fields; `None` uses the local time zone.
pub fn time_now(tz: Option<&str>) -> Result<Value, String> {
    let now = chrono::Utc::now();
    match tz {
        None => Ok(time_fields(now.with_timezone(&chrono::Local))),
        Some(name) => {
            let tz: chrono_tz::Tz = name
                .parse()
                .map_err(|_| format!("unknown time zone {name:?}"))?;
            Ok(time_fields(now.with_timezone(&tz)))
        }
    }
}

fn time_fields<Tz: TimeZone>(t: DateTime<Tz>) -> Value
where
    Tz::Offset: std::fmt::Display,
{
    json!({
        "year": t.year(),
        "month": t.month(),
        "day": t.day(),
        "hour": t.hour(),
        "minute": t.minute(),
        "second": t.second(),
        "weekday": t.weekday().to_string(),
        "hhmm": t.format("%H:%M").to_string(),
        "offsetMinutes": t.offset().fix().local_minus_utc() / 60,
    })
}

/// Installs `__host_storage_get`, `__host_storage_set`, `__host_log` and
/// `__host_time_now` on the global object.
pub fn install<'js>(
    ctx: &Ctx<'js>,
    storage: Arc<Mutex<Storage>>,
    instance_id: String,
    logbook: LogBook,
    redactor: Arc<Redactor>,
) -> rquickjs::Result<()> {
    let globals = ctx.globals();

    let store = storage.clone();
    let get = Function::new(ctx.clone(), move |key: String| -> Option<String> {
        let store = store.lock().unwrap();
        store.get(&key).map(Value::to_string)
    })?;
    globals.set("__host_storage_get", get)?;

    let set = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, key: String, json: String| -> rquickjs::Result<()> {
            let value: Value = serde_json::from_str(&json)
                .map_err(|e| Exception::throw_type(&ctx, &format!("storage.set: {e}")))?;
            storage
                .lock()
                .unwrap()
                .set(key, value)
                .map_err(|e| Exception::throw_range(&ctx, &format!("storage.set: {e}")))
        },
    )?;
    globals.set("__host_storage_set", set)?;

    let limiter = Mutex::new(LogLimiter::default());
    let log = Function::new(ctx.clone(), move |msg: String, level: String| {
        // Redact before cutting, so a cut cannot leave half a secret, and
        // again after, in case blanking control characters formed one.
        let admitted = limiter.lock().unwrap().admit(&redactor.apply(&msg));
        if let Some(line) = admitted.map(|l| redactor.apply(&l)) {
            let level = log_level(&level);
            let file_level = match level {
                LogLevel::Info => log::Level::Info,
                LogLevel::Warn => log::Level::Warn,
                LogLevel::Error => log::Level::Error,
            };
            log::log!(target: super::WIDGET_LOG_TARGET, file_level, "[{instance_id}] {line}");
            logbook.push(&instance_id, level, line);
        }
    })?;
    globals.set("__host_log", log)?;

    let now = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>, tz: Option<String>| -> rquickjs::Result<String> {
            time_now(tz.as_deref())
                .map(|v| v.to_string())
                .map_err(|e| Exception::throw_type(&ctx, &e))
        },
    )?;
    globals.set("__host_time_now", now)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::RunContext;
    use super::*;
    use crate::display::Block;
    use crate::proxy::testing::{
        accept, closed_port, ScriptServer, TestProxy, TestSite, Then, KINDS,
    };
    use crate::proxy::Settings;

    /// Serves one canned raw HTTP response to each of `n` connections.
    async fn serve(response: Vec<u8>, n: usize) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for _ in 0..n {
                let mut sock = accept(&listener).await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let _ = sock.write_all(&response).await;
                let _ = sock.shutdown().await;
            }
        });
        format!("http://{addr}/")
    }

    fn get(url: &str, allowed: &[&str]) -> HttpRequest {
        HttpRequest {
            method: "GET".into(),
            url: url.into(),
            headers: Vec::new(),
            body: None,
            allowed_hosts: allowed.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn chain(urls: &[&str]) -> Vec<url::Url> {
        urls.iter().map(|u| url::Url::parse(u).unwrap()).collect()
    }

    #[tokio::test]
    async fn policy_decision_reads_scoped_allow_list() {
        let ok = chain(&["https://api.coinbase.com/a", "https://api.coinbase.com/b"]);
        let evil = chain(&["https://api.coinbase.com/a", "https://evil.com/b"]);
        let (ok_in, evil_in) = ALLOWED_HOSTS
            .scope(vec!["api.coinbase.com".to_string()], async {
                (policy_decision(&ok), policy_decision(&evil))
            })
            .await;
        assert!(ok_in);
        assert!(!evil_in);
        assert!(!policy_decision(&ok), "no scope must deny everything");
    }

    #[tokio::test]
    async fn client_returns_small_body() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi";
        let url = serve(raw.to_vec(), 1).await;
        let resp = ReqwestClient::new().send(get(&url, &[])).await.unwrap();
        assert_eq!((resp.status, resp.body.as_str()), (200, "hi"));
    }

    #[tokio::test]
    async fn client_rejects_body_over_2mb() {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            RESPONSE_MAX_BYTES + 1
        );
        let mut raw = head.into_bytes();
        raw.extend(std::iter::repeat_n(b'a', RESPONSE_MAX_BYTES + 1));
        let url = serve(raw, 1).await;
        let err = ReqwestClient::new().send(get(&url, &[])).await.unwrap_err();
        assert!(err.to_string().contains("larger than"), "{err}");
    }

    #[tokio::test]
    async fn client_blocks_redirect_to_undeclared_host() {
        let raw = "HTTP/1.1 302 Found\r\nLocation: https://evil.com/x\r\nContent-Length: 0\r\n\r\n";
        let url = serve(raw.as_bytes().to_vec(), 1).await;
        let err = ReqwestClient::new()
            .send(get(&url, &["127.0.0.1"]))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("redirect blocked"), "{err}");
        assert!(matches!(err, HttpError::Other(_)), "{err:?}");
    }

    async fn failure(url: &str) -> HttpError {
        ReqwestClient::new().send(get(url, &[])).await.unwrap_err()
    }

    #[tokio::test]
    async fn a_refused_connection_is_offline() {
        let err = failure(&format!("https://{}/", closed_port().await)).await;
        assert!(matches!(err, HttpError::Offline(_)), "{err:?}");
    }

    /// Asks the real resolver, so it is not part of the normal test run.
    /// `.invalid` never exists (RFC 6761).
    #[tokio::test]
    #[ignore = "uses the network"]
    async fn a_failed_name_lookup_is_offline() {
        let err = failure("https://perchbar.invalid/").await;
        assert!(matches!(err, HttpError::Offline(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_server_that_breaks_off_is_not_offline() {
        // No answer to the request, and a TLS handshake that goes wrong.
        // reqwest calls the second one a connect error too.
        let plain = failure(&serve(Vec::new(), 1).await).await;
        assert!(matches!(plain, HttpError::Other(_)), "{plain:?}");
        for reply in [&b""[..], b"HTTP/1.1 400 Bad Request\r\n\r\n"] {
            let url = serve(reply.to_vec(), 1).await;
            let tls = failure(&url.replace("http:", "https:")).await;
            assert!(matches!(tls, HttpError::Other(_)), "{tls:?}");
        }
    }

    const HI: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi";

    /// A client that trusts `site`.
    fn trusting(site: &TestSite, proxies: Proxies) -> ReqwestClient {
        let cert = reqwest::Certificate::from_der(&site.cert).unwrap();
        ReqwestClient::build(Some(proxies), move |c| c.add_root_certificate(cert.clone()))
    }

    #[tokio::test]
    async fn the_proxy_gets_only_the_host_name_and_who_asks() {
        let site = TestSite::start(&["api.example.com"], HI).await;
        let proxy = TestProxy::start(Then::Join(site.addr)).await;
        let client = trusting(&site, proxy.proxies());
        let mut req = get("https://api.example.com/path?q=1", &["api.example.com"]);
        req.headers = vec![("X-Api-Key".into(), "s3cret".into())];
        let resp = client.send(req).await.unwrap();
        assert_eq!((resp.status, resp.body.as_str()), (200, "hi"));
        let name = concat!("Perchbar/", env!("CARGO_PKG_VERSION"));
        assert_eq!(
            *proxy.heads.lock().unwrap(),
            [format!(
                "CONNECT api.example.com:443 HTTP/1.1\r\nHost: api.example.com:443\r\nuser-agent: {name}\r\n\r\n"
            )]
        );
        // 22 is the start of a TLS handshake.
        assert_eq!(*proxy.first_bytes.lock().unwrap(), [22]);
    }

    /// Other programs on the PC try open local ports.
    #[tokio::test]
    async fn the_test_proxy_counts_requests_from_perchbar_only() {
        use std::os::windows::process::CommandExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let site = TestSite::start(&["api.example.com"], HI).await;
        let proxy = TestProxy::start(Then::Join(site.addr)).await;
        let stray = format!("http://{}/", proxy.addr);
        let curl = tokio::task::spawn_blocking(move || {
            std::process::Command::new("curl.exe")
                .args(["--silent", "--head", "--noproxy", "*", &stray])
                .creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0)
                .status()
        });
        // It was connected, and got no answer (52) or was cut off (55, 56).
        let code = curl.await.unwrap().unwrap().code();
        assert!(matches!(code, Some(52 | 55 | 56)), "{code:?}");
        assert!(proxy.asked().is_empty(), "{:?}", proxy.asked());

        let client = trusting(&site, proxy.proxies());
        let req = get("https://api.example.com/", &["api.example.com"]);
        assert_eq!(client.send(req).await.unwrap().body, "hi");
        let connect = "CONNECT api.example.com:443 HTTP/1.1";
        assert_eq!(proxy.asked(), [connect]);

        // The same request from this process does count.
        let mut own = tokio::net::TcpStream::connect(proxy.addr).await.unwrap();
        own.write_all(b"HEAD / HTTP/1.1\r\n\r\n").await.unwrap();
        own.read_u8().await.unwrap();
        assert_eq!(proxy.asked(), [connect, "HEAD / HTTP/1.1"]);
    }

    #[tokio::test]
    async fn a_socks_proxy_gets_only_the_host_name() {
        for (kind, sent) in [
            (
                "socks=",
                r"\x04\x01\x01\xbb\x00\x00\x00\xff\x00api.example.com\x00",
            ),
            (
                "socks5://",
                r"\x05\x01\x00\x05\x01\x00\x03\x0fapi.example.com\x01\xbb",
            ),
        ] {
            let site = TestSite::start(&["api.example.com"], HI).await;
            let proxy = TestProxy::start(Then::Join(site.addr)).await;
            let client = trusting(&site, proxy.proxies_as(kind));
            let mut req = get("https://api.example.com/path?q=1", &["api.example.com"]);
            req.headers = vec![("X-Api-Key".into(), "s3cret".into())];
            let resp = client.send(req).await.unwrap();
            assert_eq!((resp.status, resp.body.as_str()), (200, "hi"));
            let heads = proxy.heads.lock().unwrap().clone();
            assert_eq!(heads.len(), 1);
            assert_eq!(heads[0].lines().nth(1), Some(sent));
            // 22 is the start of a TLS handshake.
            assert_eq!(*proxy.first_bytes.lock().unwrap(), [22]);
        }
    }

    #[tokio::test]
    async fn without_a_proxy_a_request_goes_direct() {
        let site = TestSite::start(&["api.example.com"], HI).await;
        let (client, url) = direct(&site, Proxies::reading(|| None));
        let resp = client.send(get(&url, &["api.example.com"])).await.unwrap();
        assert_eq!(resp.body, "hi");
    }

    #[tokio::test]
    async fn a_proxy_cannot_pose_as_the_website() {
        for (kind, _) in KINDS {
            // A certificate nobody trusts, and one for another website.
            let site = TestSite::start(&["api.example.com"], HI).await;
            let proxy = TestProxy::start(Then::Join(site.addr)).await;
            let untrusting = ReqwestClient::build(Some(proxy.proxies_as(kind)), |c| c);
            let trusting = trusting(&site, proxy.proxies_as(kind));
            for (client, url) in [
                (untrusting, "https://api.example.com/"),
                (trusting, "https://other.example.com/"),
            ] {
                let err = client.send(get(url, &[])).await.unwrap_err();
                assert!(err.to_string().contains("certificate"), "{err}");
                assert!(matches!(err, HttpError::Other(_)), "{err:?}");
            }
            assert_eq!(proxy.asked().len(), 2, "{kind}");
        }
    }

    #[tokio::test]
    async fn redirects_are_checked_behind_a_proxy() {
        let to = "HTTP/1.1 302 Found\r\nLocation: https://evil.com/x\r\nContent-Length: 0\r\n\r\n";
        for (kind, line) in KINDS {
            let site = TestSite::start(&["api.example.com", "evil.com"], to).await;
            let proxy = TestProxy::start(Then::Join(site.addr)).await;
            let client = trusting(&site, proxy.proxies_as(kind));
            let req = get("https://api.example.com/", &["api.example.com"]);
            let err = client.send(req).await.unwrap_err();
            assert!(err.to_string().contains("redirect blocked"), "{err}");
            assert_eq!(proxy.asked(), [line("api.example.com")]);
        }
    }

    #[tokio::test]
    async fn an_allowed_redirect_goes_through_the_proxy_too() {
        let to =
            "HTTP/1.1 302 Found\r\nLocation: https://b.example.com/\r\nContent-Length: 0\r\n\r\n";
        let hosts = ["a.example.com", "b.example.com"];
        for (kind, line) in KINDS {
            let site = TestSite::start(&hosts, to).await;
            let proxy = TestProxy::start(Then::Join(site.addr)).await;
            let client = trusting(&site, proxy.proxies_as(kind));
            // It redirects for ever, until Perchbar stops.
            let _ = client.send(get("https://a.example.com/", &hosts)).await;
            assert_eq!(proxy.asked()[..2], hosts.map(line));
        }
    }

    #[tokio::test]
    async fn a_proxy_that_cannot_be_reached_is_offline() {
        for (kind, _) in KINDS {
            let proxies = Proxies::at(kind, closed_port().await);
            let client = ReqwestClient::build(Some(proxies), |c| c);
            let req = get("https://api.example.com/", &["api.example.com"]);
            let err = client.send(req).await.unwrap_err();
            assert!(matches!(err, HttpError::Offline(_)), "{err:?}");
            let text = err.to_string();
            assert!(
                text.contains("cannot reach the proxy set in Windows"),
                "{text}"
            );
            assert!(!text.contains("127.0.0.1"), "not for the widget: {text}");
        }
    }

    #[tokio::test]
    async fn a_socks_proxy_that_refuses_is_not_offline() {
        for (kind, answer) in [
            ("socks=", "\0\x5b\0\0\0\0\0\0"),
            ("socks5://", "\x05\x05\0\x01\0\0\0\0\0\0"),
            // It hangs up without an answer.
            ("socks=", ""),
            ("socks5://", ""),
        ] {
            let proxy = TestProxy::start(Then::Say(answer)).await;
            let client = ReqwestClient::build(Some(proxy.proxies_as(kind)), |c| c);
            let req = get("https://api.example.com/", &["api.example.com"]);
            let err = client.send(req).await.unwrap_err();
            assert!(matches!(err, HttpError::Other(_)), "{err:?}");
            let text = err.to_string();
            assert!(text.contains("through the proxy set in Windows"), "{text}");
            assert!(!text.contains("127.0.0.1"), "not for the widget: {text}");
        }
    }

    #[tokio::test]
    async fn a_proxy_that_refuses_is_not_offline() {
        for (answer, says) in [
            (
                "HTTP/1.1 407 Proxy Authentication Required\r\n\r\n",
                "authorization",
            ),
            ("HTTP/1.1 502 Bad Gateway\r\n\r\n", "unsuccessful"),
        ] {
            let proxy = TestProxy::start(Then::Say(answer)).await;
            let client = ReqwestClient::build(Some(proxy.proxies()), |c| c);
            let req = get("https://api.example.com/", &["api.example.com"]);
            let err = client.send(req).await.unwrap_err();
            assert!(matches!(err, HttpError::Other(_)), "{err:?}");
            let text = err.to_string();
            assert!(text.contains("the proxy set in Windows"), "{text}");
            assert!(text.contains(says), "{text}");
        }
    }

    #[tokio::test]
    async fn a_change_in_windows_works_without_a_restart() {
        let site = TestSite::start(&["api.example.com"], HI).await;
        let proxy = TestProxy::start(Then::Join(site.addr)).await;
        let now = Arc::new(Mutex::new(Some(Settings {
            servers: closed_port().await.to_string(),
            ..Default::default()
        })));
        let read = now.clone();
        let proxies = Proxies::reading(move || read.lock().unwrap().clone());
        let client = trusting(&site, proxies);
        let req = || get("https://api.example.com/", &["api.example.com"]);
        assert!(client.send(req()).await.is_err());
        now.lock().unwrap().as_mut().unwrap().servers = proxy.addr.to_string();
        assert_eq!(client.send(req()).await.unwrap().body, "hi");
    }

    /// A client that finds `api.example.com` at `site` without a proxy, and the
    /// address to ask for.
    fn direct(site: &TestSite, proxies: Proxies) -> (ReqwestClient, String) {
        let cert = reqwest::Certificate::from_der(&site.cert).unwrap();
        let addr = site.addr;
        let client = ReqwestClient::build(Some(proxies), move |c| {
            c.add_root_certificate(cert.clone())
                .resolve("api.example.com", addr)
        });
        let url = format!("https://api.example.com:{}/", site.addr.port());
        (client, url)
    }

    /// A widget that runs often keeps its connection to the website open.
    #[tokio::test]
    async fn a_change_in_windows_ends_the_use_of_open_connections() {
        let site = TestSite::start(&["api.example.com"], HI).await;
        let proxy = TestProxy::start(Then::Join(site.addr)).await;
        let now = Arc::new(Mutex::new(Settings::default()));
        let read = now.clone();
        let proxies = Proxies::reading(move || Some(read.lock().unwrap().clone()));
        let (client, url) = direct(&site, proxies);
        // How often the proxy was asked after two requests with each setting. A
        // widget may write the host with capitals.
        for (servers, asked, host) in [
            (String::new(), 0, "api.example.com"),
            (proxy.addr.to_string(), 1, "API.example.com"),
            (String::new(), 1, "api.example.com"),
            (proxy.addr.to_string(), 2, "API.example.com"),
        ] {
            now.lock().unwrap().servers = servers;
            for _ in 0..2 {
                let req = get(&url, &[host]);
                assert_eq!(client.send(req).await.unwrap().body, "hi");
                assert_eq!(proxy.asked().len(), asked);
            }
        }
    }

    #[tokio::test]
    async fn detection_that_finds_nothing_goes_direct() {
        let site = TestSite::start(&["api.example.com"], HI).await;
        let detect = Settings {
            detect: true,
            ..Default::default()
        };
        let (client, url) = direct(&site, Proxies::of(detect));
        let resp = client.send(get(&url, &["api.example.com"])).await.unwrap();
        assert_eq!(resp.body, "hi");
    }

    #[tokio::test]
    async fn a_silent_script_server_costs_3_seconds_at_most() {
        let site = TestSite::start(&["api.example.com"], HI).await;
        let proxy = TestProxy::start(Then::Join(site.addr)).await;
        let script = format!(
            "function FindProxyForURL(url, host) {{ return 'PROXY {}'; }}",
            proxy.addr
        );
        let server = ScriptServer::answering("200 OK", &script, Duration::from_secs(5));
        let proxies = Proxies::asking_at_once(server.settings());
        let (client, url) = direct(&site, proxies);
        // Other hosts of the widget are asked for at the same time.
        let allowed = ["api.example.com", "b.example.com", "c.example.com"];
        let started = Instant::now();
        let resp = client.send(get(&url, &allowed)).await.unwrap();
        assert_eq!(resp.body, "hi");
        let waited = started.elapsed().as_millis();
        assert!((2_900..4_500).contains(&waited), "{waited}");
        assert!(proxy.asked().is_empty(), "direct for now");
        // The answer comes later, and is there for a next run. When depends on
        // Windows, which can be busy with the scripts of other programs.
        while proxy.asked().is_empty() {
            assert!(started.elapsed() < Duration::from_secs(60), "no answer");
            tokio::time::sleep(Duration::from_millis(500)).await;
            let resp = client.send(get(&url, &allowed)).await.unwrap();
            assert_eq!(resp.body, "hi");
        }
        assert_eq!(proxy.asked().len(), 1);
    }

    #[tokio::test]
    async fn a_failed_script_is_named_when_the_request_fails_too() {
        let server = ScriptServer::answering("404 Not Found", "", Duration::ZERO);
        let nowhere = TestSite {
            addr: closed_port().await,
            cert: TestSite::start(&["api.example.com"], HI).await.cert,
        };
        let (client, url) = direct(&nowhere, Proxies::of(server.settings()));
        let err = client.send(get(&url, &[])).await.unwrap_err();
        assert!(matches!(err, HttpError::Offline(_)), "{err:?}");
        let text = err.to_string();
        assert!(
            text.contains("the proxy setup script set in Windows could not be used"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn the_next_proxy_of_a_script_is_tried_once() {
        let site = TestSite::start(&["api.example.com"], HI).await;
        let proxy = TestProxy::start(Then::Join(site.addr)).await;
        let closed = closed_port().await;
        let says = format!("PROXY {closed}; PROXY {}", proxy.addr);
        let client = trusting(&site, Proxies::of(ScriptServer::says(&says).settings()));
        let mut req = get("https://api.example.com/", &["api.example.com"]);
        req.method = "POST".into();
        req.body = Some("once".into());
        assert_eq!(client.send(req).await.unwrap().body, "hi");
        assert_eq!(proxy.asked().len(), 1);

        let says = format!(
            "PROXY {closed}; PROXY {}; PROXY {}",
            closed_port().await,
            proxy.addr
        );
        let client = trusting(&site, Proxies::of(ScriptServer::says(&says).settings()));
        let req = get("https://api.example.com/", &["api.example.com"]);
        let err = client.send(req).await.unwrap_err();
        assert!(matches!(err, HttpError::Offline(_)), "{err:?}");
        assert_eq!(proxy.asked().len(), 1, "not a third time");
    }

    #[tokio::test]
    async fn a_request_that_was_redirected_is_not_sent_again() {
        let to =
            "HTTP/1.1 302 Found\r\nLocation: https://b.example.com/\r\nContent-Length: 0\r\n\r\n";
        let hosts = ["a.example.com", "b.example.com"];
        let site = TestSite::start(&hosts, to).await;
        let proxy = TestProxy::start(Then::Join(site.addr)).await;
        let server = ScriptServer::start(&format!(
            "function FindProxyForURL(url, host) {{
                if (host == 'a.example.com') return 'PROXY {0}';
                return 'PROXY {1}; PROXY {0}';
            }}",
            proxy.addr,
            closed_port().await
        ));
        let client = trusting(&site, Proxies::of(server.settings()));
        let send = || client.send(get("https://a.example.com/", &hosts));
        assert!(send().await.is_err());
        assert_eq!(proxy.asked(), ["CONNECT a.example.com:443 HTTP/1.1"]);
        // The next request knows that the first proxy does not work.
        let _ = send().await;
        let b = "CONNECT b.example.com:443 HTTP/1.1".to_string();
        assert!(proxy.asked().contains(&b), "{:?}", proxy.asked());
    }

    /// Runs the Bitcoin Price widget that comes with Perchbar.
    async fn bitcoin_price(client: ReqwestClient) -> Vec<Block> {
        let dir = tempfile::tempdir().unwrap();
        let widgets = dir.path().join("widgets");
        crate::setup::install_bundled(&widgets, &Default::default()).unwrap();
        let widget_dir = widgets.join("bitcoin-price");
        let manifest = crate::manifest::load(&widget_dir).unwrap();
        let output = super::super::run(RunContext {
            permissions: manifest.permissions.clone(),
            manifest: Arc::new(manifest),
            widget_dir,
            instance_id: "inst-1".into(),
            settings: Map::new(),
            http: Arc::new(client),
            storage_path: dir.path().join("inst-1.json"),
            limits: Default::default(),
            logbook: LogBook::default(),
            redactor: Default::default(),
            action: None,
            media: None,
            battery: None,
            load: None,
        });
        output.await.unwrap().frames.remove(0).blocks
    }

    #[tokio::test]
    async fn a_widget_works_through_a_proxy() {
        let answer =
            "HTTP/1.1 200 OK\r\nContent-Length: 30\r\n\r\n{\"data\":{\"amount\":\"67120.41\"}}";
        for (kind, line) in KINDS {
            let site = TestSite::start(&["api.coinbase.com"], answer).await;
            let proxy = TestProxy::start(Then::Join(site.addr)).await;
            let blocks = bitcoin_price(trusting(&site, proxy.proxies_as(kind))).await;
            let price = |b: &Block| matches!(b, Block::Text { value, .. } if value == "$67,120");
            assert!(blocks.iter().any(price), "{blocks:?}");
            assert_eq!(proxy.asked(), [line("api.coinbase.com")]);
        }
    }

    /// The same with the real Coinbase.
    #[tokio::test]
    #[ignore = "uses the network"]
    async fn a_widget_reaches_its_service_through_a_proxy() {
        for (kind, line) in KINDS {
            let proxy = TestProxy::start(Then::JoinAsked).await;
            let client = ReqwestClient::build(Some(proxy.proxies_as(kind)), |c| c);
            let blocks = bitcoin_price(client).await;
            assert!(blocks.len() >= 2, "{blocks:?}");
            assert_eq!(proxy.asked(), [line("api.coinbase.com")]);
        }
    }

    #[test]
    fn log_messages_are_truncated_on_a_char_boundary() {
        let mut l = LogLimiter::default();
        let long = "a".repeat(5000);
        assert_eq!(l.admit(&long).unwrap().len(), LOG_MESSAGE_MAX_BYTES);
        // 1023 ASCII bytes then a 2-byte char straddling the limit.
        let tricky = format!("{}é{}", "a".repeat(1023), "b".repeat(10));
        assert_eq!(l.admit(&tricky).unwrap().len(), 1023);
        assert_eq!(l.admit("short").as_deref(), Some("short"));
    }

    #[test]
    fn log_messages_cannot_forge_lines_or_send_escapes() {
        let mut l = LogLimiter::default();
        let line = l.admit("a\nperchbar::x ERROR fake\x1b[31m").unwrap();
        assert_eq!(line, "a perchbar::x ERROR fake [31m");
        assert!(!line.chars().any(char::is_control), "{line:?}");
        let line = l.admit("x\r\ty\u{7f}z\u{9b}w").unwrap();
        assert_eq!(line, "x  y z w");
    }

    #[test]
    fn log_calls_are_capped_per_run() {
        let mut l = LogLimiter::default();
        for i in 0..LOG_MAX_CALLS {
            assert_eq!(l.admit("x").as_deref(), Some("x"), "call {i}");
        }
        assert_eq!(l.admit("x").as_deref(), Some("log limit reached"));
        assert_eq!(l.admit("x"), None);
        assert_eq!(l.admit("x"), None);
    }

    #[test]
    fn storage_cap_rejects_and_keeps_previous_value() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Storage::load(dir.path().join("s.json"));
        s.set("k".into(), json!("small")).unwrap();
        assert!(s
            .set("k".into(), json!("x".repeat(STORAGE_MAX_BYTES)))
            .is_err());
        assert_eq!(s.get("k"), Some(&json!("small")));
    }

    #[test]
    fn unchanged_storage_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.json");
        Storage::load(path.clone()).save_if_dirty().unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn local_time_has_all_fields() {
        let v = time_now(None).unwrap();
        for k in [
            "year",
            "month",
            "day",
            "hour",
            "minute",
            "second",
            "weekday",
            "hhmm",
            "offsetMinutes",
        ] {
            assert!(v.get(k).is_some(), "{k}");
        }
        assert_eq!(v["hhmm"].as_str().unwrap().len(), 5);
    }
}
