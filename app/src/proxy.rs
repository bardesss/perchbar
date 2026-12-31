//! The proxy that is set in Windows, for widgets and for updates.
//!
//! Not reqwest's `system-proxy` feature: that takes `https=proxy:81` for the
//! name of a computer, skips some exceptions and reads the settings only when a
//! client is built. A setup script, automatic detection and a proxy that asks
//! for a sign-in are not supported here either.

use std::ffi::OsString;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use url::{Host, Url};

/// The manual proxy settings of Windows, as Windows writes them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// `proxy:8080` for everything, or one per kind of address:
    /// `http=proxy:80;https=proxy:81`. `socks=` is for all kinds.
    pub servers: String,
    /// Addresses that do not go through the proxy: `*.example.com;<local>`.
    pub exceptions: String,
}

impl Settings {
    /// What is set in Windows now. None without a manual proxy.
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
        let [_, servers, exceptions] = unsafe {
            [
                take(config.lpszAutoConfigUrl),
                take(config.lpszProxy),
                take(config.lpszProxyBypass),
            ]
        };
        Some(Settings {
            servers: servers?,
            exceptions: exceptions.unwrap_or_default(),
        })
    }

    /// The proxy for a request to `url`. Only https goes through a proxy:
    /// Perchbar asks for nothing else.
    pub fn proxy_for(&self, url: &Url) -> Option<Url> {
        if url.scheme() != "https" || self.is_exception(url) {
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
        // This PC itself is always an exception in Windows too.
        let (name, this_pc) = match host {
            Host::Domain(d) => (d.to_ascii_lowercase(), d.eq_ignore_ascii_case("localhost")),
            Host::Ipv4(ip) => (ip.to_string(), Ipv4Addr::is_loopback(&ip)),
            Host::Ipv6(ip) => (format!("[{ip}]"), Ipv6Addr::is_loopback(&ip)),
        };
        let local = matches!(host, Host::Domain(_)) && !name.contains('.');
        this_pc
            || split(&self.exceptions).any(|entry| {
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
                port.is_none_or(|p| Some(p) == url.port_or_known_default())
                    && matches(pattern, &name)
            })
    }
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

/// Where the clients ask which proxy to use. They ask again for each new
/// connection, so a change in Windows works without a restart.
#[derive(Clone)]
pub struct Proxies(Arc<dyn Fn() -> Option<Settings> + Send + Sync>);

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
        Some(Proxies(Arc::new(Settings::read)))
    }

    pub fn proxy_for(&self, url: &Url) -> Option<Url> {
        (self.0)()?.proxy_for(url)
    }
}

/// A proxy and a website on this PC, for the tests of both clients.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::net::SocketAddr;
    use std::sync::Mutex;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    impl Proxies {
        pub fn fixed(servers: &str, exceptions: &str) -> Proxies {
            let settings = Settings {
                servers: servers.into(),
                exceptions: exceptions.into(),
            };
            Proxies(Arc::new(move || Some(settings.clone())))
        }

        /// Asks `read` each time.
        pub fn reading(read: impl Fn() -> Option<Settings> + Send + Sync + 'static) -> Proxies {
            Proxies(Arc::new(read))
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

    /// A kind of proxy: what Windows writes before its address, and what the
    /// first line in `heads` says when a client asks for `host:443`.
    type Kind = (&'static str, fn(&str) -> String);

    pub const KINDS: [Kind; 3] = [
        ("", |host| format!("CONNECT {host}:443 HTTP/1.1")),
        ("socks=", |host| format!("SOCKS4a {host}:443")),
        ("socks5://", |host| format!("SOCKS5 {host}:443")),
    ];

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
                while let Ok((client, _)) = listener.accept().await {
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

        /// `kind` is the first part of one of `KINDS`.
        pub fn proxies_as(&self, kind: &str) -> Proxies {
            Proxies::fixed(&format!("{kind}{}", self.addr), "")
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
                    tokio::spawn(async move {
                        let mut client = tls.accept(client).await?;
                        read_head(&mut client).await?;
                        client.write_all(answer.as_bytes()).await?;
                        client.shutdown().await
                    });
                }
            });
            site
        }
    }

    /// A local address where nothing listens.
    pub async fn closed_port() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proxy(servers: &str, exceptions: &str, url: &str) -> Option<String> {
        let settings = Settings {
            servers: servers.into(),
            exceptions: exceptions.into(),
        };
        let proxy = settings.proxy_for(&Url::parse(url).unwrap());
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
}
