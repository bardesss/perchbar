//! Each bundled template runs in the real sandbox against a fake HTTP client.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{json, Map, Value};

use perchbar::battery::{Device, Kind};
use perchbar::display::{Block, Color, Output};
use perchbar::logbook::LogBook;
use perchbar::manifest::{self, Manifest};
use perchbar::media::{Command, Done, Media, Session, Status};
use perchbar::sandbox::{
    self, HttpClient, HttpError, HttpFuture, HttpRequest, HttpResponse, Limits, MediaRun,
    RunContext, RunError,
};
use perchbar::setup;

/// Answers each request with the next queued body and records the URLs.
#[derive(Default)]
struct FakeHttp {
    bodies: Mutex<VecDeque<String>>,
    urls: Mutex<Vec<String>>,
}

impl FakeHttp {
    fn with(bodies: &[&str]) -> Arc<FakeHttp> {
        Arc::new(FakeHttp {
            bodies: Mutex::new(bodies.iter().map(|b| b.to_string()).collect()),
            urls: Mutex::new(Vec::new()),
        })
    }
}

impl HttpClient for FakeHttp {
    fn send(&self, req: HttpRequest) -> HttpFuture<'_> {
        self.urls.lock().unwrap().push(req.url.clone());
        let body = self.bodies.lock().unwrap().pop_front();
        Box::pin(async move {
            let body = body.ok_or(HttpError::Other("no more fake responses".into()))?;
            Ok(HttpResponse {
                status: 200,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body,
            })
        })
    }
}

/// The bundled templates installed into a temp widgets folder.
struct Installed {
    dir: tempfile::TempDir,
    logbook: LogBook,
}

impl Installed {
    fn new() -> Installed {
        let dir = tempfile::tempdir().unwrap();
        setup::install_bundled(&dir.path().join("widgets"), &Default::default()).unwrap();
        let logbook = LogBook::default();
        Installed { dir, logbook }
    }

    fn widget_dir(&self, id: &str) -> PathBuf {
        self.dir.path().join("widgets").join(id)
    }

    fn manifest(&self, id: &str) -> Manifest {
        manifest::load(&self.widget_dir(id)).unwrap()
    }

    /// Manifest defaults overlaid with `overrides`.
    fn settings(&self, id: &str, overrides: Value) -> Map<String, Value> {
        let mut out: Map<String, Value> = self
            .manifest(id)
            .settings
            .iter()
            .filter_map(|f| f.default.clone().map(|d| (f.key.clone(), d)))
            .collect();
        if let Value::Object(o) = overrides {
            out.extend(o);
        }
        out
    }

    async fn run(
        &self,
        id: &str,
        overrides: Value,
        http: Arc<dyn HttpClient>,
    ) -> Result<Output, RunError> {
        self.run_with(id, overrides, http, None, None).await
    }

    async fn run_with(
        &self,
        id: &str,
        overrides: Value,
        http: Arc<dyn HttpClient>,
        action: Option<&str>,
        media: Option<MediaRun>,
    ) -> Result<Output, RunError> {
        sandbox::run(RunContext {
            manifest: Arc::new(self.manifest(id)),
            widget_dir: self.widget_dir(id),
            instance_id: "inst-00000001".into(),
            settings: self.settings(id, overrides),
            http,
            storage_path: self.dir.path().join("storage").join("inst-00000001.json"),
            limits: Limits::default(),
            permissions: self.manifest(id).permissions,
            logbook: self.logbook.clone(),
            redactor: Default::default(),
            action: action.map(String::from),
            media,
            battery: None,
            load: None,
        })
        .await
    }
}

const PRICE: &str = r#"{"data":{"amount":"67120.41"}}"#;
const LOWER_PRICE: &str = r#"{"data":{"amount":"66000.00"}}"#;

/// The text blocks of the first frame, as (value, color).
fn texts(out: &Output) -> Vec<(String, Color)> {
    out.frames[0]
        .blocks
        .iter()
        .filter_map(|b| match b {
            Block::Text { value, color, .. } => Some((value.clone(), *color)),
            _ => None,
        })
        .collect()
}

fn price_color(out: &Output) -> Color {
    texts(out)
        .into_iter()
        .find(|(v, _)| v.starts_with('$'))
        .map(|(_, c)| c)
        .expect("no price text")
}

#[tokio::test]
async fn bitcoin_template_renders_price() {
    let w = Installed::new();
    let out = w
        .run("bitcoin-price", json!({}), FakeHttp::with(&[PRICE]))
        .await
        .unwrap();
    let blocks = &out.frames[0].blocks;
    assert!(
        matches!(&blocks[0], Block::Icon { name: Some(n), .. } if n == "bitcoin"),
        "{blocks:?}"
    );
    assert!(
        texts(&out).iter().any(|(v, _)| v == "$67,120"),
        "{blocks:?}"
    );
    let tooltip = out.frames[0].tooltip.as_deref().unwrap();
    assert!(
        tooltip.starts_with("BTC-USD $67,120.41 \u{b7} updated "),
        "{tooltip}"
    );
}

#[tokio::test]
async fn bitcoin_template_shows_symbol_for_other_coins() {
    let w = Installed::new();
    let out = w
        .run(
            "bitcoin-price",
            json!({"coin": "ETH", "currency": "EUR"}),
            FakeHttp::with(&[r#"{"data":{"amount":"3120.5"}}"#]),
        )
        .await
        .unwrap();
    let t = texts(&out);
    assert_eq!(t[0].0, "ETH");
    assert!(t.iter().any(|(v, _)| v == "\u{20ac}3,121"), "{t:?}");
}

#[tokio::test]
async fn bitcoin_template_colors_down_on_drop() {
    let w = Installed::new();
    let http = FakeHttp::with(&[PRICE, LOWER_PRICE]);
    let first = w
        .run("bitcoin-price", json!({}), http.clone())
        .await
        .unwrap();
    assert_eq!(price_color(&first), Color::Default);
    let second = w.run("bitcoin-price", json!({}), http).await.unwrap();
    assert_eq!(price_color(&second), Color::Down);
    // Two stored points: the sparkline appears.
    assert!(
        second.frames[0]
            .blocks
            .iter()
            .any(|b| matches!(b, Block::Spark { values, .. } if values.len() == 2)),
        "{second:?}"
    );
}

#[tokio::test]
async fn bitcoin_template_only_calls_coinbase() {
    let w = Installed::new();
    let http = FakeHttp::with(&[PRICE, PRICE]);
    w.run("bitcoin-price", json!({}), http.clone())
        .await
        .unwrap();
    w.run(
        "bitcoin-price",
        json!({"coin": "SOL", "currency": "GBP"}),
        http.clone(),
    )
    .await
    .unwrap();
    let urls = http.urls.lock().unwrap().clone();
    assert_eq!(urls.len(), 2);
    for u in &urls {
        let parsed = url::Url::parse(u).unwrap();
        assert_eq!(parsed.scheme(), "https", "{u}");
        assert_eq!(parsed.host_str(), Some("api.coinbase.com"), "{u}");
    }
    assert!(urls[1].ends_with("/v2/prices/SOL-GBP/spot"), "{urls:?}");
}

#[tokio::test]
async fn bitcoin_template_reports_missing_price_clearly() {
    let w = Installed::new();
    for body in [
        r#"{"errors":[{"id":"not_found"}]}"#,
        "null",
        r#"{"data":null}"#,
    ] {
        let res = w
            .run("bitcoin-price", json!({}), FakeHttp::with(&[body]))
            .await;
        match res {
            Err(e) => assert_eq!(e.shown(), "Coinbase sent no price for BTC-USD", "{body}"),
            other => panic!("{body}: expected an error, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn bitcoin_template_tooltip_has_four_decimals_below_one() {
    let w = Installed::new();
    let out = w
        .run(
            "bitcoin-price",
            json!({"coin": "DOGE"}),
            FakeHttp::with(&[r#"{"data":{"amount":"0.123456"}}"#]),
        )
        .await
        .unwrap();
    let tooltip = out.frames[0].tooltip.as_deref().unwrap();
    assert!(tooltip.starts_with("DOGE-USD $0.1235 \u{b7} "), "{tooltip}");
}

const BTC: (&str, u16, &str) = (
    "/products/BTC-USD/stats",
    200,
    r#"{"open":"66000.00","last":"67120.41"}"#,
);
const ETH: (&str, u16, &str) = (
    "/products/ETH-USD/stats",
    200,
    r#"{"open":"2000","last":"1950"}"#,
);
const AAPL: (&str, u16, &str) = (
    "symbol=AAPL",
    200,
    r#"{"c":338.58,"d":-4.82,"dp":-1.4036,"h":343.18,"l":338.12,"o":342,"pc":343.4,"t":1798657011}"#,
);
const KEY: &str = "test-key-123456";

/// Answers by the end of the URL, for widgets with several requests at a
/// time. A URL without an answer fails like a lost connection.
struct RoutedHttp {
    answers: Vec<(&'static str, u16, &'static str)>,
    requests: Mutex<Vec<HttpRequest>>,
}

impl RoutedHttp {
    fn with(answers: &[(&'static str, u16, &'static str)]) -> Arc<RoutedHttp> {
        Arc::new(RoutedHttp {
            answers: answers.to_vec(),
            requests: Mutex::default(),
        })
    }
}

impl HttpClient for RoutedHttp {
    fn send(&self, req: HttpRequest) -> HttpFuture<'_> {
        let answer = self.answers.iter().find(|a| req.url.ends_with(a.0));
        self.requests.lock().unwrap().push(req);
        Box::pin(async move {
            let (_, status, body) = answer.ok_or(HttpError::Offline("no connection".into()))?;
            Ok(HttpResponse {
                status: *status,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: body.to_string(),
            })
        })
    }
}

/// Each frame's texts joined by spaces, with the color of the last one.
fn frame_texts(out: &Output) -> Vec<(String, Color)> {
    out.frames
        .iter()
        .map(|f| {
            let mut color = Color::Default;
            let mut words = Vec::new();
            for b in &f.blocks {
                match b {
                    Block::Text {
                        value, color: c, ..
                    } => {
                        words.push(value.clone());
                        color = *c;
                    }
                    Block::Icon { name: Some(n), .. } => words.push(format!("<{n}>")),
                    other => panic!("unexpected {other:?}"),
                }
            }
            (words.join(" "), color)
        })
        .collect()
}

fn tooltip(out: &Output, frame: usize) -> &str {
    out.frames[frame].tooltip.as_deref().unwrap()
}

#[tokio::test]
async fn prices_template_rotates_coins_without_a_key() {
    let w = Installed::new();
    let http = RoutedHttp::with(&[BTC, ETH]);
    let out = w
        .run(
            "rotating-prices",
            json!({"coins": [" btc ", "ETH", "BTC", ""]}),
            http.clone(),
        )
        .await
        .unwrap();
    assert_eq!(
        frame_texts(&out),
        [
            ("BTC $67,120 +1.7%".into(), Color::Up),
            ("ETH $1,950 -2.5%".into(), Color::Down)
        ]
    );
    assert_eq!(out.rotate, Some(6));
    assert!(
        tooltip(&out, 0).starts_with("BTC $67,120.41 \u{b7} +1.7% in 24 hours\nUpdated "),
        "{}",
        tooltip(&out, 0)
    );
    for r in http.requests.lock().unwrap().iter() {
        assert!(
            r.url.starts_with("https://api.exchange.coinbase.com/"),
            "{}",
            r.url
        );
        assert!(r.headers.is_empty(), "{:?}", r.headers);
    }
}

#[tokio::test]
async fn prices_template_adds_stocks_with_the_key_in_a_header() {
    let w = Installed::new();
    let http = RoutedHttp::with(&[BTC, AAPL]);
    let out = w
        .run(
            "rotating-prices",
            json!({"coins": ["BTC"], "stocks": ["aapl"], "finnhubKey": KEY, "rotate": 9}),
            http.clone(),
        )
        .await
        .unwrap();
    assert_eq!(
        frame_texts(&out),
        [
            ("BTC $67,120 +1.7%".into(), Color::Up),
            ("AAPL $338.58 -1.4%".into(), Color::Down)
        ]
    );
    assert_eq!(out.rotate, Some(9));
    assert!(
        tooltip(&out, 1).contains("-1.4% since the previous close"),
        "{}",
        tooltip(&out, 1)
    );
    // The key goes to Finnhub only, never in a URL, and is not shown.
    for r in http.requests.lock().unwrap().iter() {
        assert!(!r.url.contains(KEY), "{}", r.url);
        let sent = r.headers.iter().any(|(_, v)| v == KEY);
        assert_eq!(sent, r.url.starts_with("https://finnhub.io/"), "{}", r.url);
    }
    assert!(!serde_json::to_string(&out).unwrap().contains(KEY));
}

#[tokio::test]
async fn prices_template_without_a_key_keeps_the_coins() {
    let w = Installed::new();
    for (key, answers) in [
        (json!(" "), vec![BTC]),
        (
            json!(KEY),
            vec![BTC, ("symbol=AAPL", 401, r#"{"error":"Invalid API key"}"#)],
        ),
    ] {
        let http = RoutedHttp::with(&answers);
        let out = w
            .run(
                "rotating-prices",
                json!({"coins": ["BTC"], "stocks": ["AAPL"], "finnhubKey": key}),
                http.clone(),
            )
            .await
            .unwrap();
        let t = frame_texts(&out);
        assert_eq!(t[0].0, "BTC $67,120 +1.7%");
        assert!(t[1].0.ends_with(" <warning>"), "{t:?}");
        assert!(tooltip(&out, 1).contains("API key"), "{}", tooltip(&out, 1));
        assert!(!tooltip(&out, 1).contains(KEY));
        assert_eq!(http.requests.lock().unwrap().len(), answers.len());
    }
}

#[tokio::test]
async fn prices_template_marks_only_the_wrong_tickers() {
    let w = Installed::new();
    let http = RoutedHttp::with(&[
        ("/products/NOPE-USD/stats", 404, r#"{"message":"NotFound"}"#),
        BTC,
        (
            "symbol=ZZZZ",
            200,
            r#"{"c":0,"d":null,"dp":null,"h":0,"l":0,"o":0,"pc":0,"t":0}"#,
        ),
        ("symbol=ASML.AX", 403, r#"{"error":"no access"}"#),
        AAPL,
    ]);
    let out = w
        .run(
            "rotating-prices",
            json!({"coins": ["NOPE", "BTC"], "stocks": ["ZZZZ", "ASML.AX", "AAPL"], "finnhubKey": KEY}),
            http,
        )
        .await
        .unwrap();
    let t: Vec<String> = frame_texts(&out).into_iter().map(|(t, _)| t).collect();
    assert_eq!(
        t,
        [
            "NOPE <warning>",
            "BTC $67,120 +1.7%",
            "ZZZZ <warning>",
            "ASML.AX <warning>",
            "AAPL $338.58 -1.4%"
        ]
    );
    assert_eq!(tooltip(&out, 0), "Coinbase has no price for NOPE in USD");
    assert_eq!(tooltip(&out, 2), "Finnhub has no US stock ZZZZ");
    assert!(tooltip(&out, 3).contains("with your plan"));
}

#[tokio::test]
async fn prices_template_keeps_the_last_price_of_a_failed_request() {
    let w = Installed::new();
    let settings = json!({"coins": ["BTC", "ETH"]});
    let run = |http| w.run("rotating-prices", settings.clone(), http);
    // Never fetched before: a warning with the reason.
    let busy = ("/products/ETH-USD/stats", 503, "busy");
    let out = run(RoutedHttp::with(&[BTC, busy])).await.unwrap();
    assert_eq!(frame_texts(&out)[1].0, "ETH <warning>");
    assert_eq!(tooltip(&out, 1), "Coinbase returned HTTP 503");

    run(RoutedHttp::with(&[BTC, ETH])).await.unwrap();
    // Twice: the old price survives more than one failure.
    for _ in 0..2 {
        let out = run(RoutedHttp::with(&[BTC])).await.unwrap();
        let t = frame_texts(&out);
        assert_eq!(t[0], ("BTC $67,120 +1.7%".into(), Color::Up));
        assert_eq!(t[1], ("ETH $1,950 -2.5%".into(), Color::Muted));
        let tip = tooltip(&out, 1);
        assert!(
            tip.contains("Not updated since ") && tip.contains("no connection"),
            "{tip}"
        );
    }

    // Nothing answers: the run fails, so Perchbar keeps what it showed.
    match run(RoutedHttp::with(&[])).await {
        Err(RunError::Offline(e)) => assert!(e.to_string().contains("no connection"), "{e}"),
        other => panic!("expected Offline error, got {other:?}"),
    }
}

#[tokio::test]
async fn prices_template_shows_small_prices_and_at_most_twelve() {
    let w = Installed::new();
    let shib = (
        "/products/SHIB-EUR/stats",
        200,
        r#"{"open":"0.00000285","last":"0.00000285"}"#,
    );
    let doge = (
        "/products/DOGE-EUR/stats",
        200,
        r#"{"open":"0","last":"0.03623"}"#,
    );
    let mut coins = vec!["SHIB".to_string(), "DOGE".into()];
    coins.extend((0..11).map(|i| format!("C{i}")));
    let out = w
        .run(
            "rotating-prices",
            json!({"coins": coins, "currency": "EUR"}),
            RoutedHttp::with(&[shib, doge]),
        )
        .await
        .unwrap();
    let t = frame_texts(&out);
    assert_eq!(t.len(), 12);
    assert_eq!(
        t[0],
        ("SHIB \u{20ac}0.00000285 0.0%".into(), Color::Default)
    );
    assert_eq!(t[1].0, "DOGE \u{20ac}0.0362 0.0%");
    assert!(tooltip(&out, 0).ends_with("Only the first 12 of 13 are shown"));
}

#[tokio::test]
async fn prices_template_without_items_asks_for_one() {
    let w = Installed::new();
    let http = RoutedHttp::with(&[]);
    let out = w
        .run("rotating-prices", json!({"coins": []}), http.clone())
        .await
        .unwrap();
    assert_eq!(tooltip(&out, 0), "Add a coin or a stock in the settings");
    assert!(http.requests.lock().unwrap().is_empty());
}

const EU_KEY: &str = "test-eu-key-987654";
const ASML_ISIN: (&str, u16, &str) = (
    "/ticker/ASML?mic=XAMS",
    200,
    r#"{"ticker":"ASML","mic":"XAMS","count":1,"isins":["NL0010273215"],"ambiguous":false}"#,
);
const EU_PRICES: (&str, u16, &str) = (
    "/last-prices-pc/?pairs=XAMS:NL0010273215,XETR:DE0007164600",
    200,
    r#"{"NL0010273215":{"XAMS":{"EUR":{"p":1294.6,"t":1798648783.1,"pcp":1297.2,"pcpt":1798562383.0}}},
        "DE0007164600":{"XETR":{"EUR":{"p":195.5,"t":1798636099.2,"pcp":193.16,"pcpt":1798550000.0}}}}"#,
);

#[tokio::test]
async fn prices_template_shows_european_stocks() {
    let w = Installed::new();
    let http = RoutedHttp::with(&[
        ASML_ISIN,
        (
            "/ticker/SAP?mic=XETR",
            200,
            r#"{"count":1,"isins":["DE0007164600"]}"#,
        ),
        ("/ticker/ZZZZ?mic=XAMS", 200, r#"{"count":0,"isins":[]}"#),
        EU_PRICES,
        BTC,
        AAPL,
    ]);
    let settings = json!({"coins": ["BTC"], "stocks": ["asml.as", "ZZZZ.AS", "SAP.XETR", "AAPL"],
        "finnhubKey": KEY, "sparceroKey": EU_KEY});
    for _ in 0..2 {
        let out = w
            .run("rotating-prices", settings.clone(), http.clone())
            .await
            .unwrap();
        assert_eq!(
            frame_texts(&out),
            [
                ("BTC $67,120 +1.7%".into(), Color::Up),
                ("ASML.AS \u{20ac}1,295 -0.2%".into(), Color::Down),
                ("ZZZZ.AS <warning>".into(), Color::Default),
                ("SAP.XETR \u{20ac}195.50 +1.2%".into(), Color::Up),
                ("AAPL $338.58 -1.4%".into(), Color::Down)
            ]
        );
        assert!(tooltip(&out, 1).starts_with("ASML.AS \u{20ac}1,294.60 "));
        assert!(tooltip(&out, 1).ends_with("Data by Sparcero"));
        assert_eq!(
            tooltip(&out, 2),
            "Sparcero knows no stocks called ZZZZ on XAMS"
        );
    }
    let requests = http.requests.lock().unwrap();
    let count = |end: &str| requests.iter().filter(|r| r.url.ends_with(end)).count();
    // A known stock is looked up once; prices come in one request per run.
    assert_eq!(count(ASML_ISIN.0), 1);
    assert_eq!(count(EU_PRICES.0), 2);
    // Each key goes to its own service only, in a header.
    for r in requests.iter() {
        assert!(!r.url.contains(KEY) && !r.url.contains(EU_KEY), "{}", r.url);
        let host = url::Url::parse(&r.url).unwrap();
        let expected: Vec<(String, String)> = match host.host_str().unwrap() {
            "finnhub.io" => vec![("X-Finnhub-Token".into(), KEY.into())],
            "api.exchange.coinbase.com" => vec![],
            _ => vec![("Authorization".into(), format!("Bearer {EU_KEY}"))],
        };
        assert_eq!(r.headers, expected, "{}", r.url);
    }
}

#[tokio::test]
async fn prices_template_without_sparcero_keeps_the_rest() {
    let w = Installed::new();
    let run = |key: &str, http| {
        w.run(
            "rotating-prices",
            json!({"coins": ["BTC"], "stocks": ["ASML.AS"], "sparceroKey": key}),
            http,
        )
    };
    // No key: no request to Sparcero, and a hint that names the site.
    let http = RoutedHttp::with(&[BTC]);
    let out = run("", http.clone()).await.unwrap();
    assert_eq!(frame_texts(&out)[1].0, "EU stocks <warning>");
    assert!(tooltip(&out, 1).contains("sparcero.com"));
    assert_eq!(http.requests.lock().unwrap().len(), 1);

    let refused = (
        "/ticker/ASML?mic=XAMS",
        401,
        r#"{"error":"invalid_api_key"}"#,
    );
    let out = run(EU_KEY, RoutedHttp::with(&[BTC, refused]))
        .await
        .unwrap();
    assert_eq!(frame_texts(&out)[0].0, "BTC $67,120 +1.7%");
    assert!(tooltip(&out, 1).contains("does not accept the API key"));

    // Found, but the prices do not come: the old price stays, in gray.
    let one = (
        "/last-prices-pc/?pairs=XAMS:NL0010273215",
        200,
        r#"{"NL0010273215":{"XAMS":{"EUR":{"p":1294.6,"t":1,"pcp":1297.2,"pcpt":1}}}}"#,
    );
    run(EU_KEY, RoutedHttp::with(&[BTC, ASML_ISIN, one]))
        .await
        .unwrap();
    let out = run(EU_KEY, RoutedHttp::with(&[BTC])).await.unwrap();
    assert_eq!(
        frame_texts(&out)[1],
        ("ASML.AS \u{20ac}1,295 -0.2%".into(), Color::Muted)
    );
}

#[tokio::test]
async fn world_clock_two_cities_rotates() {
    let w = Installed::new();
    let out = w
        .run("world-clock", json!({}), FakeHttp::with(&[]))
        .await
        .unwrap();
    assert_eq!(out.frames.len(), 2);
    assert_eq!(out.rotate, Some(6));
    let tokyo = out.frames[1].tooltip.as_deref().unwrap();
    assert!(tokyo.starts_with("Tokyo \u{b7} "), "{tokyo}");
    assert!(tokyo.ends_with(" \u{b7} UTC+9"), "{tokyo}");
    assert!(texts(&out)[0].0.starts_with("Amsterdam "));
}

#[tokio::test]
async fn world_clock_one_city_is_one_frame() {
    let w = Installed::new();
    let out = w
        .run(
            "world-clock",
            json!({"cities": ["Tokyo|Asia/Tokyo"]}),
            FakeHttp::with(&[]),
        )
        .await
        .unwrap();
    assert_eq!(out.frames.len(), 1);
    assert_eq!(out.rotate, None);
    let t = &texts(&out)[0].0;
    assert!(
        t.starts_with("Tokyo ") && t.len() == "Tokyo 22:05".len(),
        "{t}"
    );
}

#[tokio::test]
async fn world_clock_bad_timezone_is_error() {
    let w = Installed::new();
    let res = w
        .run(
            "world-clock",
            json!({"cities": ["X|Mars/Base"]}),
            FakeHttp::with(&[]),
        )
        .await;
    match res {
        Err(e) => assert_eq!(
            e.shown(),
            "Unknown time zone \"Mars/Base\" in \"X|Mars/Base\""
        ),
        other => panic!("expected Script error, got {other:?}"),
    }
}

const PLACE: &str = r#"{"results":[{"name":"Berlin","latitude":52.52437,"longitude":13.41053,"country":"Germany"}]}"#;

fn weather(temperature: f64, code: u32, is_day: u8) -> String {
    json!({
        "current": {"temperature_2m": temperature, "apparent_temperature": 5.0, "weather_code": code,
            "is_day": is_day, "relative_humidity_2m": 83, "wind_speed_10m": 14.0},
        "daily": {"temperature_2m_max": [9.9], "temperature_2m_min": [6.8]}
    })
    .to_string()
}

fn icon_name(out: &Output) -> &str {
    match &out.frames[0].blocks[0] {
        Block::Icon { name: Some(n), .. } => n,
        other => panic!("expected an icon, got {other:?}"),
    }
}

#[tokio::test]
async fn weather_template_shows_temperature_and_details() {
    let w = Installed::new();
    let http = FakeHttp::with(&[PLACE, &weather(8.2, 61, 1)]);
    let out = w
        .run("current-weather", json!({"place": " Berlin "}), http)
        .await
        .unwrap();
    assert_eq!(icon_name(&out), "rain");
    assert_eq!(texts(&out)[0].0, "8\u{b0}C");
    let tooltip = out.frames[0].tooltip.as_deref().unwrap();
    assert!(
        tooltip.starts_with(
            "Berlin, Germany \u{b7} Light rain\n\
             Feels like 5\u{b0} \u{b7} High 10\u{b0} \u{b7} Low 7\u{b0}\n\
             Wind 14 km/h \u{b7} Humidity 83%\nUpdated "
        ),
        "{tooltip}"
    );
    assert!(
        tooltip.ends_with("Weather data by Open-Meteo.com"),
        "{tooltip}"
    );
}

#[tokio::test]
async fn weather_template_without_a_place_asks_for_one() {
    let w = Installed::new();
    for settings in [json!({}), json!({"place": "  "})] {
        let http = FakeHttp::with(&[]);
        let out = w
            .run("current-weather", settings, http.clone())
            .await
            .unwrap();
        assert_eq!(texts(&out)[0].0, "Set a place");
        assert!(http.urls.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn weather_template_shows_a_moon_on_a_clear_night() {
    let w = Installed::new();
    let bodies = [weather(3.0, 0, 0), weather(3.0, 0, 1), weather(3.0, 3, 0)];
    let http = FakeHttp::with(&[PLACE, &bodies[0], &bodies[1], &bodies[2]]);
    for icon in ["moon", "sun", "cloud"] {
        let out = w
            .run("current-weather", json!({"place": "Berlin"}), http.clone())
            .await
            .unwrap();
        assert_eq!(icon_name(&out), icon);
    }
}

#[tokio::test]
async fn weather_template_looks_a_place_up_once() {
    let w = Installed::new();
    let body = weather(46.8, 71, 1);
    let http = FakeHttp::with(&[PLACE, &body, &body, PLACE, &body]);
    for (place, unit) in [
        ("Berlin", "\u{b0}C"),
        ("Berlin", "\u{b0}F"),
        ("Paris, Texas", "\u{b0}F"),
    ] {
        let settings = json!({"place": place, "unit": unit});
        let out = w
            .run("current-weather", settings, http.clone())
            .await
            .unwrap();
        assert_eq!(texts(&out)[0].0, format!("47{unit}"));
        let tooltip = out.frames[0].tooltip.as_deref().unwrap();
        let mph = unit == "\u{b0}F";
        assert_eq!(tooltip.contains("Wind 14 mph"), mph, "{tooltip}");
    }
    let urls = http.urls.lock().unwrap().clone();
    let hosts: Vec<String> = urls
        .iter()
        .map(|u| url::Url::parse(u).unwrap().host_str().unwrap().to_string())
        .collect();
    let (search, forecast) = ("geocoding-api.open-meteo.com", "api.open-meteo.com");
    assert_eq!(hosts, [search, forecast, forecast, search, forecast]);
    assert!(
        urls[1].contains("latitude=52.52&longitude=13.41&"),
        "{urls:?}"
    );
    assert!(!urls[1].contains("fahrenheit") && urls[2].contains("fahrenheit"));
    assert!(urls[3].ends_with("name=Paris%2C%20Texas"), "{urls:?}");
}

#[tokio::test]
async fn weather_template_reports_errors_clearly() {
    let w = Installed::new();
    for (bodies, message) in [
        (
            vec![r#"{"generationtime_ms":0.1}"#],
            "Cannot find \"Berlin\"",
        ),
        (
            vec![PLACE, r#"{"current":{}}"#],
            "sent no weather for Berlin, Germany",
        ),
        // The place is known by now; without an answer the PC is offline.
        (vec![], "no more fake responses"),
    ] {
        let res = w
            .run(
                "current-weather",
                json!({"place": "Berlin"}),
                FakeHttp::with(&bodies),
            )
            .await;
        match res {
            Err(e) => {
                assert!(e.shown().contains(message), "{e}");
                assert!(!e.shown().contains("script error"), "{e}");
            }
            other => panic!("{message}: expected an error, got {other:?}"),
        }
    }
}

/// The answer to a forecast in quarters of an hour, as (mm, cm of snow). The
/// first quarter ends `first_end` seconds from now, and each value is what
/// falls before its time, as Open-Meteo sends it.
fn quarters(first_end: i64, values: &[(f64, f64)]) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let times: Vec<i64> = (0..values.len() as i64)
        .map(|i| now + first_end + i * 900)
        .collect();
    let (mm, cm): (Vec<f64>, Vec<f64>) = values.iter().copied().unzip();
    json!({"utc_offset_seconds": 0,
        "minutely_15": {"time": times, "precipitation": mm, "snowfall": cm}})
    .to_string()
}

const DRY: (f64, f64) = (0.0, 0.0);
const WET: (f64, f64) = (0.3, 0.0);
const SNOW: (f64, f64) = (0.3, 0.21);

/// A dry forecast of `n` quarters with `wet` ones in it. The first quarter
/// ended a minute ago, so the second ends 14 minutes from now.
fn forecast(n: usize, wet: std::ops::Range<usize>, what: (f64, f64)) -> String {
    let mut values = vec![DRY; n];
    values[wet].fill(what);
    quarters(-60, &values)
}

async fn rain(overrides: Value, forecast: &str) -> Result<Output, RunError> {
    let mut settings = json!({"place": "Berlin"});
    let more = overrides.as_object().unwrap().clone();
    settings.as_object_mut().unwrap().extend(more);
    Installed::new()
        .run("rain-soon", settings, FakeHttp::with(&[PLACE, forecast]))
        .await
}

/// The icon and text, and the lines of the tooltip without the last one.
async fn rain_shows(overrides: Value, forecast: &str) -> (String, Vec<String>) {
    let out = rain(overrides, forecast).await.unwrap();
    let mut lines: Vec<String> = out.frames[0]
        .tooltip
        .as_deref()
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    let last = lines.pop().unwrap();
    assert!(last.starts_with("Updated "), "{last}");
    assert!(last.ends_with("Weather data by Open-Meteo.com"), "{last}");
    assert_eq!(lines.remove(0), "Berlin, Germany");
    (format!("{} {}", icon_name(&out), texts(&out)[0].0), lines)
}

#[tokio::test]
async fn rain_soon_says_when_rain_starts() {
    // Dry for three quarters, then two quarters of rain.
    let (shown, tooltip) = rain_shows(json!({}), &forecast(12, 4..6, WET)).await;
    assert_eq!(shown, "rain in 45 min");
    assert_eq!(
        tooltip,
        [
            "Rain starts in about 45 min and stops in about 1 h 15 min",
            "About 0.6 mm"
        ]
    );
}

#[tokio::test]
async fn rain_soon_says_when_rain_stops() {
    let (shown, tooltip) = rain_shows(json!({}), &forecast(12, 0..3, WET)).await;
    assert_eq!(shown, "rain stops in 30 min");
    assert_eq!(
        tooltip,
        ["Rain now, stops in about 30 min", "About another 0.6 mm"]
    );
}

#[tokio::test]
async fn rain_soon_shows_rain_that_does_not_stop_in_time() {
    let (shown, tooltip) = rain_shows(json!({}), &forecast(12, 0..12, WET)).await;
    assert_eq!(shown, "rain for 2+ h");
    assert_eq!(
        tooltip,
        [
            "Rain now, not expected to stop in the next 2 hours",
            "About another 2.7 mm in that time"
        ]
    );
    // It starts within the two hours and stops after them.
    let (shown, tooltip) = rain_shows(json!({}), &forecast(12, 7..11, WET)).await;
    assert_eq!(shown, "rain in 1 h 30 min");
    assert_eq!(
        tooltip,
        [
            "Rain starts in about 1 h 30 min and does not stop in the next 2 hours",
            "About 0.9 mm in that time"
        ]
    );
}

#[tokio::test]
async fn rain_soon_says_dry() {
    // Rain that is over, rain after the two hours, and only traces.
    for f in [
        forecast(12, 0..1, WET),
        forecast(12, 10..12, WET),
        forecast(12, 0..12, (0.09, 0.0)),
    ] {
        let (shown, tooltip) = rain_shows(json!({}), &f).await;
        assert_eq!(shown, "cloud Dry", "{f}");
        assert_eq!(
            tooltip,
            ["No rain or snow expected in the next 2 hours"],
            "{f}"
        );
    }
    let (shown, _) = rain_shows(json!({}), &forecast(12, 3..4, (0.1, 0.0))).await;
    assert_eq!(shown, "rain in 30 min");
}

#[tokio::test]
async fn rain_soon_looks_as_far_ahead_as_chosen() {
    // Rain from 90 minutes until three hours from now.
    let f = forecast(20, 7..13, WET);
    for (ahead, text) in [
        ("1 hour", "cloud Dry"),
        ("2 hours", "rain in 1 h 30 min"),
        ("4 hours", "rain in 1 h 30 min"),
    ] {
        let (shown, tooltip) = rain_shows(json!({"ahead": ahead}), &f).await;
        assert_eq!(shown, text, "{ahead}");
        let stops = tooltip[0].contains("stops in about 3 h");
        assert_eq!(stops, ahead == "4 hours", "{tooltip:?}");
    }
    let (_, tooltip) = rain_shows(json!({"ahead": "1 hour"}), &f).await;
    assert_eq!(tooltip, ["No rain or snow expected in the next hour"]);
}

#[tokio::test]
async fn rain_soon_counts_snow() {
    let (shown, tooltip) = rain_shows(json!({}), &forecast(12, 2..4, SNOW)).await;
    assert_eq!(shown, "snow in 15 min");
    assert_eq!(
        tooltip,
        [
            "Snow starts in about 15 min and stops in about 45 min",
            "About 0.6 mm of water, with 0.4 cm of snow"
        ]
    );
    let (shown, tooltip) = rain_shows(json!({}), &forecast(12, 0..3, SNOW)).await;
    assert_eq!(shown, "snow stops in 30 min");
    assert_eq!(
        tooltip,
        [
            "Snow now, stops in about 30 min",
            "About another 0.6 mm of water, with 0.4 cm of snow"
        ]
    );
    let (shown, _) = rain_shows(json!({}), &forecast(12, 0..12, SNOW)).await;
    assert_eq!(shown, "snow for 2+ h");
    // Mostly rain with a little snow in it is rain.
    let (shown, _) = rain_shows(json!({}), &forecast(12, 2..4, (1.0, 0.07))).await;
    assert_eq!(shown, "rain in 15 min");
}

#[tokio::test]
async fn rain_soon_knows_that_a_value_is_of_the_quarter_before_its_time() {
    // One wet quarter, which is the second value. It ends this many seconds
    // from now.
    for (end, text) in [
        (-5, "cloud Dry"),
        (60, "rain stops in 5 min"),
        (895, "rain stops in 15 min"),
        (960, "rain in 5 min"),
        (1800, "rain in 15 min"),
    ] {
        let mut values = vec![DRY; 14];
        values[1] = WET;
        // A dry quarter goes before the first one, so that now is always in it.
        values.insert(0, DRY);
        let f = quarters(end - 1800, &values);
        assert_eq!(rain_shows(json!({}), &f).await.0, text, "{end}");
    }
}

#[tokio::test]
async fn rain_soon_does_not_depend_on_the_time_zone_of_the_place() {
    let w = Installed::new();
    for (name, offset) in [("Honolulu", -36000), ("Kathmandu", 20700)] {
        let place = PLACE.replace("Berlin", name);
        let mut body: Value = serde_json::from_str(&forecast(12, 4..6, WET)).unwrap();
        body["utc_offset_seconds"] = json!(offset);
        let http = FakeHttp::with(&[&place, &body.to_string()]);
        let out = w
            .run("rain-soon", json!({"place": name}), http.clone())
            .await
            .unwrap();
        assert_eq!(texts(&out)[0].0, "in 45 min", "{name}");
        // Seconds since 1970 are the same everywhere.
        let urls = http.urls.lock().unwrap().clone();
        assert!(urls[1].contains("&timeformat=unixtime"), "{urls:?}");
    }
}

#[tokio::test]
async fn rain_soon_never_says_dry_without_all_the_data() {
    let good: Value = serde_json::from_str(&forecast(12, 0..0, WET)).unwrap();
    let with = |change: fn(&mut Value)| {
        let mut body = good.clone();
        change(&mut body["minutely_15"]);
        body.to_string()
    };
    for body in [
        "null".to_string(),
        "{}".to_string(),
        r#"{"minutely_15":{}}"#.to_string(),
        r#"{"minutely_15":{"time":[],"precipitation":[],"snowfall":[]}}"#.to_string(),
        with(|m| m["precipitation"][3] = Value::Null),
        with(|m| m["snowfall"][3] = Value::Null),
        with(|m| m["time"][3] = Value::Null),
        with(|m| m["precipitation"].as_array_mut().unwrap().truncate(5)),
        with(|m| {
            m.as_object_mut().unwrap().remove("snowfall");
        }),
        // A quarter is missing in between.
        with(|m| {
            for key in ["time", "precipitation", "snowfall"] {
                m[key].as_array_mut().unwrap().remove(4);
            }
        }),
        // Too short, too old and too late.
        forecast(8, 0..0, WET),
        quarters(-36_000, &[DRY; 12]),
        quarters(2_000, &[DRY; 12]),
    ] {
        match rain(json!({"hide": true}), &body).await {
            Err(e) => assert_eq!(
                e.shown(),
                "Open-Meteo sent no complete forecast for Berlin, Germany",
                "{body}"
            ),
            other => panic!("{body}: expected an error, got {other:?}"),
        }
    }
    // What is over, or after the chosen time, does not matter.
    let body = with(|m| {
        m["precipitation"][0] = Value::Null;
        m["precipitation"][11] = Value::Null;
    });
    assert_eq!(rain_shows(json!({}), &body).await.0, "cloud Dry");
}

#[tokio::test]
async fn rain_soon_hides_only_when_asked_and_dry() {
    let dry = forecast(12, 0..0, WET);
    let out = rain(json!({"hide": true}), &dry).await.unwrap();
    assert_eq!(
        out.hide.as_deref(),
        Some("No rain or snow expected in the next 2 hours")
    );
    for (hide, body) in [(false, dry), (true, forecast(12, 4..6, WET))] {
        let out = rain(json!({"hide": hide}), &body).await.unwrap();
        assert_eq!(out.hide, None);
    }
}

#[tokio::test]
async fn rain_soon_without_a_place_asks_for_one() {
    let w = Installed::new();
    for settings in [json!({"hide": true}), json!({"place": "  "})] {
        let http = FakeHttp::with(&[]);
        let out = w.run("rain-soon", settings, http.clone()).await.unwrap();
        assert_eq!(texts(&out)[0].0, "Set a place");
        assert!(http.urls.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn rain_soon_looks_a_place_up_once() {
    let w = Installed::new();
    let f = forecast(12, 0..0, WET);
    let http = FakeHttp::with(&[PLACE, &f, &f, PLACE, &f]);
    for place in ["Berlin", "Berlin", "Paris, Texas"] {
        w.run("rain-soon", json!({"place": place}), http.clone())
            .await
            .unwrap();
    }
    let urls = http.urls.lock().unwrap().clone();
    let (search, forecast) = (
        "https://geocoding-api.open-meteo.com/v1/search?",
        "https://api.open-meteo.com/v1/forecast?latitude=52.52&longitude=13.41&",
    );
    let starts = [search, forecast, forecast, search, forecast];
    assert_eq!(urls.len(), starts.len());
    for (url, start) in urls.iter().zip(starts) {
        assert!(url.starts_with(start), "{url}");
    }
    assert!(urls[3].ends_with("name=Paris%2C%20Texas"), "{urls:?}");
}

#[tokio::test]
async fn rain_soon_reports_an_unknown_place() {
    let w = Installed::new();
    let http = FakeHttp::with(&["{}"]);
    match w.run("rain-soon", json!({"place": "Xyzzy"}), http).await {
        Err(e) => assert!(e.shown().starts_with("Cannot find \"Xyzzy\""), "{e}"),
        other => panic!("expected an error, got {other:?}"),
    }
}

/// Players with made-up songs; keeps the commands it got.
struct Player {
    list: Vec<Session>,
    takes: bool,
    sent: Mutex<Vec<(String, Command)>>,
}

impl Player {
    fn with(list: Vec<Session>) -> Arc<Player> {
        Arc::new(Player {
            list,
            takes: true,
            sent: Mutex::default(),
        })
    }

    fn sent(&self) -> Vec<(String, Command)> {
        self.sent.lock().unwrap().clone()
    }
}

impl Media for Player {
    fn listen(&self, _on: bool) {}

    fn sessions(&self) -> Vec<Session> {
        self.list.clone()
    }

    fn send(&self, id: &str, command: Command) -> Done {
        self.sent.lock().unwrap().push((id.to_string(), command));
        let takes = self.takes;
        Box::pin(async move { takes })
    }

    fn shown(&self, _covers: Vec<String>) {}
}

const STORE_SPOTIFY: &str = "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify";

/// At 60 of 240 seconds.
fn song(id: &str, app: &str, status: Status) -> Session {
    Session {
        id: id.into(),
        app: app.into(),
        app_name: format!("{id} app"),
        title: format!("{id} title"),
        artist: format!("{id} artist"),
        album: format!("{id} album"),
        status,
        position: 60.0,
        at: Instant::now(),
        duration: 240.0,
        can_play_pause: true,
        can_next: true,
        can_previous: true,
        cover: Some(format!("{id}-cover")),
    }
}

fn spotify(status: Status) -> Session {
    song("spotify", STORE_SPOTIFY, status)
}

async fn now_playing(
    w: &Installed,
    overrides: Value,
    action: Option<&str>,
    player: &Arc<Player>,
) -> Output {
    let sessions = player.sessions();
    let media = MediaRun {
        // The moment the made-up positions are for.
        at: sessions.first().map_or_else(Instant::now, |s| s.at),
        sessions,
        player: player.clone(),
    };
    let http = FakeHttp::with(&[]);
    let out = w
        .run_with("now-playing", overrides, http.clone(), action, Some(media))
        .await
        .unwrap();
    assert!(http.urls.lock().unwrap().is_empty());
    out
}

/// One session, default settings, no click.
async fn show(s: Session) -> Output {
    now_playing(&Installed::new(), json!({}), None, &Player::with(vec![s])).await
}

/// Each block of a frame in one word.
fn shape(out: &Output, frame: usize) -> Vec<String> {
    let blocks = &out.frames[frame].blocks;
    blocks
        .iter()
        .map(|b| match b {
            Block::Image { src, .. } => format!("image {}", src.as_deref().unwrap_or("-")),
            Block::Icon { name, color, .. } => {
                let muted = if *color == Color::Muted { " muted" } else { "" };
                format!("{}{muted}", name.as_deref().unwrap())
            }
            Block::Text { value, .. } => format!("text {value}"),
            Block::Stack { top, bottom } => match (&**top, &**bottom) {
                (Block::Text { value, .. }, Block::Bar { .. }) => format!("bar under {value}"),
                _ => panic!("{b:?}"),
            },
            _ => panic!("{b:?}"),
        })
        .collect()
}

/// (value, perSecond) of the bar in the first frame.
fn bar(out: &Output) -> Option<(f64, f64)> {
    out.frames[0].blocks.iter().find_map(|b| match b {
        Block::Stack { bottom, .. } => match &**bottom {
            Block::Bar {
                value, per_second, ..
            } => Some((*value, *per_second)),
            _ => None,
        },
        _ => None,
    })
}

/// Whether the song of each frame slides.
fn scrolls(out: &Output) -> Vec<bool> {
    let blocks = out.frames.iter().flat_map(|f| &f.blocks);
    blocks
        .filter_map(|b| match b {
            Block::Text { scroll, .. } => Some(*scroll),
            Block::Stack { top, .. } => match &**top {
                Block::Text { scroll, .. } => Some(*scroll),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// (action, label, disabled) of each button in the first frame.
fn buttons(out: &Output) -> Vec<(String, String, bool)> {
    let blocks = &out.frames[0].blocks;
    blocks
        .iter()
        .filter_map(|b| b.button())
        .map(|b| (b.action.to_string(), b.label.to_string(), b.disabled))
        .collect()
}

fn tip(out: &Output) -> &str {
    out.frames[0].tooltip.as_deref().unwrap()
}

#[tokio::test]
async fn now_playing_shows_cover_song_and_buttons() {
    let out = show(spotify(Status::Playing)).await;
    let controls = ["previous", "pause", "next"];
    for (frame, text) in ["spotify title", "spotify artist"].iter().enumerate() {
        let song = format!("bar under {text}");
        let mut want = vec!["image spotify-cover", song.as_str()];
        want.extend(controls);
        assert_eq!(shape(&out, frame), want);
    }
    assert_eq!(out.frames.len(), 2);
    assert_eq!(out.rotate, Some(6));
    assert_eq!(out.key.as_deref(), Some("spotify title\nspotify artist"));
    let button = |action: &str, label: &str| (action.to_string(), label.to_string(), false);
    assert_eq!(
        buttons(&out),
        [
            button("previous", "Previous"),
            button("toggle", "Pause"),
            button("next", "Next")
        ]
    );
    let (value, per_second) = bar(&out).unwrap();
    assert!((value - 0.25).abs() < 1e-9, "{value}");
    assert!((per_second - 1.0 / 240.0).abs() < 1e-9, "{per_second}");
    let Block::Stack { top, bottom } = &out.frames[0].blocks[1] else {
        panic!("no song");
    };
    assert!(
        matches!(
            &**top,
            Block::Text {
                size: perchbar::display::TextSize::Small,
                width: Some(90),
                ..
            }
        ),
        "{top:?}"
    );
    assert!(matches!(
        &**bottom,
        Block::Bar {
            width: Some(90),
            ..
        }
    ));
    assert_eq!(
        tip(&out),
        "spotify title \u{b7} spotify artist \u{b7} spotify album \u{b7} spotify app"
    );
}

#[tokio::test]
async fn now_playing_paused() {
    let w = Installed::new();
    let player = Player::with(vec![spotify(Status::Paused)]);
    let out = now_playing(&w, json!({"scroll": true}), None, &player).await;
    assert_eq!(buttons(&out)[1].1, "Play");
    assert_eq!(shape(&out, 0)[3], "play");
    assert_eq!(bar(&out), Some((0.25, 0.0)));
    assert_eq!(scrolls(&out), [false, false]);
}

#[tokio::test]
async fn now_playing_follows_only_spotify() {
    let w = Installed::new();
    let other = song("other", "Other.Player", Status::Playing);
    for app in [STORE_SPOTIFY, "Spotify.exe"] {
        let paused = song("spotify", app, Status::Paused);
        let player = Player::with(vec![other.clone(), paused]);
        let out = now_playing(&w, json!({}), Some("toggle"), &player).await;
        assert!(tip(&out).starts_with("spotify title"), "{app}");
        assert_eq!(player.sent(), [("spotify".to_string(), Command::PlayPause)]);
    }
    let player = Player::with(vec![other]);
    let out = now_playing(&w, json!({}), Some("toggle"), &player).await;
    assert_eq!(shape(&out, 0), ["music muted"]);
    assert_eq!(tip(&out), "Spotify is not playing");
    assert!(player.sent().is_empty());
}

#[tokio::test]
async fn now_playing_any_player_takes_the_one_that_plays() {
    let w = Installed::new();
    let any = json!({"player": "Any player"});
    let first = |status| song("first", "First.Player", status);
    let mut empty = first(Status::Stopped);
    empty.title.clear();
    for (list, shown) in [
        // A stopped player without a song does not hide the next one.
        (vec![empty, spotify(Status::Paused)], "spotify"),
        (
            vec![first(Status::Paused), spotify(Status::Playing)],
            "spotify",
        ),
        (
            vec![first(Status::Paused), spotify(Status::Paused)],
            "first",
        ),
        (
            vec![first(Status::Playing), spotify(Status::Playing)],
            "first",
        ),
    ] {
        let player = Player::with(list);
        let out = now_playing(&w, any.clone(), Some("next"), &player).await;
        assert!(tip(&out).starts_with(shown), "{shown}");
        assert_eq!(player.sent(), [(shown.to_string(), Command::Next)]);
    }
    let out = now_playing(&w, any, None, &Player::with(vec![])).await;
    assert_eq!(shape(&out, 0), ["music muted"]);
    assert_eq!(tip(&out), "Nothing is playing");
}

#[tokio::test]
async fn now_playing_shows_nothing_for_an_empty_stopped_player() {
    let mut s = spotify(Status::Stopped);
    // With its last song it is still something to show.
    assert_eq!(shape(&show(s.clone()).await, 0)[3], "play");
    s.title.clear();
    let out = show(s).await;
    assert_eq!(shape(&out, 0), ["music muted"]);
    assert!(buttons(&out).is_empty());
}

#[tokio::test]
async fn now_playing_hides_only_when_asked_and_nothing_plays() {
    let w = Installed::new();
    let fields = w.manifest("now-playing").settings;
    let hide = fields.iter().find(|f| f.key == "hide").unwrap();
    assert_eq!(hide.label, "Hide when nothing is playing");
    assert_eq!(hide.default, Some(json!(false)));

    let mut empty = spotify(Status::Stopped);
    empty.title.clear();
    for (choice, why) in [
        ("Spotify", "Spotify is not playing"),
        ("Any player", "Nothing is playing"),
    ] {
        let on = json!({"player": choice, "hide": true});
        for list in [vec![], vec![empty.clone()]] {
            let player = Player::with(list);
            let out = now_playing(&w, on.clone(), None, &player).await;
            assert_eq!(out.hide.as_deref(), Some(why));
            let off = json!({"player": choice, "hide": false});
            let out = now_playing(&w, off, None, &player).await;
            assert_eq!(out.hide, None);
            assert_eq!(shape(&out, 0), ["music muted"]);
            assert_eq!(tip(&out), why);
        }
        // Paused, and stopped with its last song, there is a song to show.
        for status in [Status::Playing, Status::Paused, Status::Stopped] {
            let player = Player::with(vec![spotify(status)]);
            let out = now_playing(&w, on.clone(), None, &player).await;
            assert_eq!(out.hide, None);
            assert!(tip(&out).starts_with("spotify title"));
        }
    }
}

#[tokio::test]
async fn now_playing_switches_combine() {
    let w = Installed::new();
    let player = Player::with(vec![spotify(Status::Playing)]);
    for bits in 0..16 {
        let [cover, song, controls, progress] = [1, 2, 4, 8].map(|b| bits & b != 0);
        let settings = json!({
            "cover": cover, "song": song, "controls": controls, "progress": progress
        });
        let out = now_playing(&w, settings.clone(), None, &player).await;
        let mut want = Vec::new();
        if cover {
            want.push("image spotify-cover");
        }
        if song {
            want.push(if progress {
                "bar under spotify title"
            } else {
                "text spotify title"
            });
        }
        if controls {
            want.extend(["previous", "pause", "next"]);
        }
        if want.is_empty() {
            want.push("music");
        }
        assert_eq!(shape(&out, 0), want, "{settings}");
        assert_eq!(out.frames.len(), if song { 2 } else { 1 }, "{settings}");
        assert!(tip(&out).starts_with("spotify title"), "{settings}");
        if let Some(Block::Text { width, size, .. }) = out.frames[0]
            .blocks
            .iter()
            .find(|b| matches!(b, Block::Text { .. }))
        {
            assert_eq!(*width, Some(90));
            assert_eq!(*size, perchbar::display::TextSize::Normal);
        }
    }
}

#[tokio::test]
async fn now_playing_with_missing_fields() {
    type Change = fn(&mut Session);
    let controls = ["previous", "pause", "next"];
    let cases: [(&str, Change, &[&str]); 7] = [
        (
            "no artist",
            |s| s.artist.clear(),
            &["image spotify-cover", "bar under spotify title"],
        ),
        (
            "artist is the title",
            |s| s.artist = s.title.clone(),
            &["image spotify-cover", "bar under spotify title"],
        ),
        (
            "no duration",
            |s| {
                s.artist.clear();
                s.duration = 0.0;
            },
            &["image spotify-cover", "text spotify title"],
        ),
        (
            "no cover",
            |s| {
                s.artist.clear();
                s.cover = None;
            },
            &["image -", "bar under spotify title"],
        ),
        (
            "no title",
            |s| {
                s.artist.clear();
                s.title.clear();
            },
            &["image spotify-cover", "bar under spotify app"],
        ),
        (
            "no title and no name",
            |s| {
                s.title.clear();
                s.app_name.clear();
            },
            &["image spotify-cover"],
        ),
        (
            "nothing at all",
            |s| {
                s.title.clear();
                s.artist.clear();
                s.album.clear();
                s.app_name.clear();
                s.cover = None;
                s.duration = 0.0;
            },
            &["image -"],
        ),
    ];
    for (name, change, want) in cases {
        let mut s = spotify(Status::Playing);
        change(&mut s);
        let out = show(s).await;
        let want: Vec<&str> = want.iter().chain(&controls).copied().collect();
        assert_eq!(shape(&out, 0), want, "{name}");
        assert_eq!(out.frames.len(), 1, "{name}");
        let words = out.frames[0].tooltip.clone().unwrap_or_default() + &shape(&out, 0).join(" ");
        assert!(
            !words.contains("undefined") && !words.contains("null"),
            "{name}: {words}"
        );
        assert!(!words.contains("\u{b7}  \u{b7}"), "{name}: {words}");
    }
}

#[tokio::test]
async fn now_playing_takes_any_length_and_position() {
    let mut s = spotify(Status::Playing);
    // Cut at 300 characters in the middle, this leaves half an emoji.
    s.title = format!("a{}", "\u{1f3b5}".repeat(499));
    s.duration = 0.5;
    let out = show(s).await;
    assert_eq!(out.key.as_deref().unwrap().chars().count(), 300);
    assert_eq!(bar(&out), Some((1.0, 1.0)));
}

#[tokio::test]
async fn now_playing_disables_what_the_player_does_not_allow() {
    type Change = fn(&mut Session);
    let cases: [Change; 3] = [
        |s| s.can_previous = false,
        |s| s.can_play_pause = false,
        |s| s.can_next = false,
    ];
    for (i, change) in cases.iter().enumerate() {
        let mut s = spotify(Status::Playing);
        change(&mut s);
        let disabled: Vec<bool> = buttons(&show(s).await).iter().map(|b| b.2).collect();
        let want: Vec<bool> = (0..3).map(|n| n == i).collect();
        assert_eq!(disabled, want);
    }
}

const ACTIONS: [(&str, Command); 3] = [
    ("previous", Command::Previous),
    ("toggle", Command::PlayPause),
    ("next", Command::Next),
];

#[tokio::test]
async fn now_playing_buttons() {
    let w = Installed::new();
    for (action, command) in ACTIONS {
        for takes in [true, false] {
            let player = Arc::new(Player {
                list: vec![spotify(Status::Playing)],
                takes,
                sent: Mutex::default(),
            });
            let out = now_playing(&w, json!({}), Some(action), &player).await;
            assert_eq!(player.sent(), [("spotify".to_string(), command)]);
            assert_eq!(buttons(&out).len(), 3);
        }
        // The player closed just before the click.
        let gone = Player::with(vec![]);
        let out = now_playing(&w, json!({}), Some(action), &gone).await;
        assert_eq!(shape(&out, 0), ["music muted"]);
        assert!(gone.sent().is_empty());
    }
    let player = Player::with(vec![spotify(Status::Playing)]);
    now_playing(&w, json!({}), None, &player).await;
    assert!(player.sent().is_empty());
}

#[tokio::test]
async fn now_playing_scrolls_only_when_asked() {
    let w = Installed::new();
    let player = Player::with(vec![spotify(Status::Playing)]);
    for progress in [true, false] {
        for scroll in [true, false] {
            let settings = json!({"scroll": scroll, "progress": progress});
            let out = now_playing(&w, settings, None, &player).await;
            assert_eq!(scrolls(&out), [scroll, scroll]);
        }
    }
    let out = now_playing(&w, json!({}), None, &player).await;
    assert_eq!(scrolls(&out), [false, false]);
}

#[tokio::test]
async fn now_playing_keeps_nothing() {
    let w = Installed::new();
    for (action, _) in ACTIONS {
        let refuses = Arc::new(Player {
            list: vec![spotify(Status::Playing)],
            takes: false,
            sent: Mutex::default(),
        });
        now_playing(&w, json!({}), Some(action), &refuses).await;
    }
    assert!(!w.dir.path().join("storage").exists());
    let lines = w.logbook.lines("inst-00000001");
    let lines: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(lines.len(), 3, "{lines:?}");
    for (line, (action, _)) in lines.iter().zip(ACTIONS) {
        assert!(line.contains(action), "{line}");
        for private in ["title", "artist", "album"] {
            assert!(!line.contains(private), "{line}");
        }
    }
}

fn line_count(path: &Path) -> usize {
    std::fs::read_to_string(path).unwrap().lines().count()
}

#[test]
fn bundled_templates_pass_manifest_validation() {
    let w = Installed::new();
    let ids: Vec<&str> = setup::BUNDLED.iter().map(|t| t.id).collect();
    assert_eq!(
        ids,
        [
            "bitcoin-price",
            "world-clock",
            "current-weather",
            "rotating-prices",
            "now-playing",
            "device-battery",
            "pc-load",
            "rain-soon",
            "countdown"
        ]
    );
    for id in ids {
        let dir = w.widget_dir(id);
        let m = manifest::load(&dir).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert_eq!(m.id, id);
        assert!(line_count(&dir.join("widget.js")) < 130, "{id}/widget.js");
        let readme = line_count(&dir.join("README.md"));
        assert!(
            (5..=10).contains(&readme),
            "{id}/README.md has {readme} lines"
        );
    }
}

fn device(name: &str, kind: Kind, level: u8) -> Device {
    Device {
        name: name.into(),
        kind,
        level,
    }
}

fn three() -> Vec<Device> {
    vec![
        device("Ann's Buds", Kind::Headset, 80),
        device("Desk Keys", Kind::Keyboard, 21),
        device("Travel Mouse", Kind::Mouse, 20),
    ]
}

async fn batteries(overrides: Value, devices: Vec<Device>) -> Output {
    let w = Installed::new();
    let out = sandbox::run(RunContext {
        manifest: Arc::new(w.manifest("device-battery")),
        widget_dir: w.widget_dir("device-battery"),
        instance_id: "inst-00000001".into(),
        settings: w.settings("device-battery", overrides),
        http: FakeHttp::with(&[]),
        storage_path: w.dir.path().join("storage").join("inst-00000001.json"),
        limits: Limits::default(),
        permissions: w.manifest("device-battery").permissions,
        logbook: w.logbook.clone(),
        redactor: Default::default(),
        action: None,
        media: None,
        battery: Some(devices),
        load: None,
    })
    .await
    .unwrap();
    // A name must not stay behind anywhere.
    assert!(!w.dir.path().join("storage").exists());
    assert!(w.logbook.lines("inst-00000001").is_empty());
    out
}

/// Each frame as text: `headset 80%`, with a `!` when it warns.
fn levels(out: &Output) -> Vec<String> {
    let block = |b: &Block| match b {
        Block::Icon {
            name: Some(name), ..
        } => name.clone(),
        Block::Text { value, color, .. } => match color {
            Color::Warn => format!("{value}!"),
            _ => value.clone(),
        },
        other => panic!("unexpected {other:?}"),
    };
    let frame = |f: &perchbar::display::Frame| {
        let blocks: Vec<String> = f.blocks.iter().map(block).collect();
        blocks.join(" ")
    };
    out.frames.iter().map(frame).collect()
}

#[tokio::test]
async fn device_battery_shows_all_side_by_side() {
    let out = batteries(json!({}), three()).await;
    assert_eq!(levels(&out), ["headset 80% keyboard 21% mouse 20%!"]);
    assert_eq!(
        tooltip(&out, 0),
        "Ann's Buds: 80%\nDesk Keys: 21%\nTravel Mouse: 20%"
    );
    let one = batteries(json!({}), vec![device("Pad", Kind::Controller, 0)]).await;
    assert_eq!(levels(&one), ["controller 0%!"]);
    let one = batteries(json!({}), vec![device("Phone", Kind::Other, 100)]).await;
    assert_eq!(levels(&one), ["battery 100%"]);
}

#[tokio::test]
async fn device_battery_in_turn_and_with_names() {
    let out = batteries(json!({"show": "In turn", "names": true}), three()).await;
    assert_eq!(
        levels(&out),
        [
            "headset Ann's Buds 80%",
            "keyboard Desk Keys 21%",
            "mouse Travel Mouse 20%!"
        ]
    );
    let long = vec![device(&"\u{1F3A7}".repeat(40), Kind::Headset, 50)];
    let out = batteries(json!({"names": true}), long).await;
    let want = format!("headset {}… 50%", "\u{1F3A7}".repeat(19));
    assert_eq!(levels(&out), [want]);
}

#[tokio::test]
async fn device_battery_puts_the_fifth_in_the_next_turn() {
    let many = |n: usize| (0..n).map(|i| device(&format!("D{i:02}"), Kind::Mouse, 50));
    let out = batteries(json!({}), many(5).collect()).await;
    assert_eq!(
        levels(&out),
        ["mouse 50% mouse 50% mouse 50% mouse 50%", "mouse 50%"]
    );
    let out = batteries(json!({"show": "In turn"}), many(40).collect()).await;
    assert_eq!(out.frames.len(), 16);
}

#[tokio::test]
async fn device_battery_shows_the_chosen_devices_in_that_order() {
    let chosen = |rows: Value| batteries(json!({ "devices": rows }), three());
    let out = chosen(json!([" mouse ", "", "ANN"])).await;
    assert_eq!(levels(&out), ["mouse 20%! headset 80%"]);
    let out = chosen(json!(["desk", "keys"])).await;
    assert_eq!(levels(&out), ["keyboard 21%"], "there once");
    assert_eq!(levels(&chosen(json!(["", " "])).await).len(), 1);
    let out = chosen(json!(["printer"])).await;
    assert_eq!(tooltip(&out, 0), "None of the chosen devices is connected");
}

#[tokio::test]
async fn device_battery_shows_both_with_the_same_name() {
    let pods = vec![
        device("Pods", Kind::Headset, 30),
        device("Pods", Kind::Headset, 90),
    ];
    for settings in [json!({}), json!({"devices": ["pods"]})] {
        let out = batteries(settings, pods.clone()).await;
        assert_eq!(levels(&out), ["headset 30% headset 90%"]);
    }
}

#[tokio::test]
async fn device_battery_warns_at_the_chosen_percentage() {
    let at = |low: Value| batteries(json!({ "low": low }), three());
    assert_eq!(
        levels(&at(json!(21)).await),
        ["headset 80% keyboard 21%! mouse 20%!"]
    );
    let flat = vec![device("M", Kind::Mouse, 1)];
    let out = batteries(json!({"low": 0}), flat).await;
    assert_eq!(levels(&out), ["mouse 1%"]);
}

#[tokio::test]
async fn device_battery_hides_only_when_asked_and_nothing_is_connected() {
    let none = "No Bluetooth device with a battery level is connected";
    let out = batteries(json!({}), Vec::new()).await;
    assert_eq!(levels(&out), ["battery"]);
    assert_eq!(tooltip(&out, 0), none);
    let hide = json!({"hide": true});
    let out = batteries(hide.clone(), Vec::new()).await;
    assert_eq!(out.hide.as_deref(), Some(none));
    assert_eq!(batteries(hide, three()).await.hide, None);
}

/// Runs Countdown as if the clock of the PC says `now`: year, month, day,
/// hour and minute.
async fn countdown_at(now: (i32, u32, u32, u32, u32), overrides: Value) -> Output {
    let w = Installed::new();
    let path = w.widget_dir("countdown").join("widget.js");
    let script = std::fs::read_to_string(&path).unwrap();
    let start = "export default async function update(";
    assert!(script.contains(start));
    let (year, month, day, hour, minute) = now;
    let clock = json!({
        "year": year, "month": month, "day": day, "hour": hour, "minute": minute, "second": 0,
    });
    let script = script.replace(start, "async function update(")
        + &format!(
            "\nexport default (input) => update({{ ...input, time: {{ now: () => ({clock}) }} }});\n"
        );
    std::fs::write(&path, script).unwrap();
    w.run("countdown", overrides, FakeHttp::with(&[]))
        .await
        .unwrap()
}

/// The one text on the taskbar at noon of a day.
async fn countdown(now: (i32, u32, u32), overrides: Value) -> String {
    let out = countdown_at((now.0, now.1, now.2, 12, 0), overrides).await;
    let t = texts(&out);
    assert_eq!((out.frames.len(), t.len()), (1, 1), "{out:?}");
    t[0].0.clone()
}

#[tokio::test]
async fn countdown_counts_the_days() {
    let holiday = json!({"name": " Summer holiday ", "date": "2027-07-15"});
    for (today, text) in [
        ((2027, 1, 2), "Summer holiday 194d"),
        ((2027, 7, 13), "Summer holiday 2d"),
        ((2027, 7, 14), "Summer holiday tomorrow"),
        ((2027, 7, 15), "Summer holiday today"),
        ((2027, 7, 16), "Summer holiday 1d ago"),
        ((2027, 7, 18), "Summer holiday 3d ago"),
        ((2028, 7, 15), "Summer holiday 366d ago"),
    ] {
        assert_eq!(countdown(today, holiday.clone()).await, text);
    }
}

#[tokio::test]
async fn countdown_reads_well_without_a_name() {
    for (today, text) in [
        ((2027, 1, 2), "194d"),
        ((2027, 7, 14), "Tomorrow"),
        ((2027, 7, 15), "Today"),
        ((2027, 7, 18), "3d ago"),
    ] {
        let only_date = json!({"name": "  ", "date": "2027-07-15"});
        assert_eq!(countdown(today, only_date).await, text);
        let out = countdown_at(
            (today.0, today.1, today.2, 12, 0),
            json!({"date": "2027-07-15"}),
        )
        .await;
        assert_eq!(texts(&out)[0].0, text);
        assert_eq!(tooltip(&out, 0), "Thursday 15 July 2027");
    }
}

#[tokio::test]
async fn countdown_without_a_date_asks_for_one() {
    // The last ones can only come from a settings file that someone edited.
    for s in [
        json!({}),
        json!({"name": "Summer holiday"}),
        json!({"date": ""}),
        json!({"date": "soon"}),
        json!({"date": "2027-02-30"}),
    ] {
        let out = countdown_at((2027, 1, 2, 12, 0), s).await;
        assert_eq!(
            texts(&out),
            [("Set a date".to_string(), Color::Muted)],
            "{out:?}"
        );
    }
}

#[tokio::test]
async fn countdown_changes_at_midnight_and_not_before() {
    let s = json!({"date": "2027-07-15"});
    for (now, text) in [
        ((2027, 7, 13, 23, 59), "2d"),
        ((2027, 7, 14, 0, 0), "Tomorrow"),
        ((2027, 7, 14, 23, 59), "Tomorrow"),
        ((2027, 7, 15, 0, 0), "Today"),
        ((2027, 7, 15, 23, 59), "Today"),
        ((2027, 7, 16, 0, 0), "1d ago"),
    ] {
        let out = countdown_at(now, s.clone()).await;
        assert_eq!(texts(&out)[0].0, text, "{now:?}");
    }
}

#[tokio::test]
async fn countdown_is_not_moved_by_daylight_saving_time() {
    // The clocks of the EU change on 28 March and 31 October 2027, those of
    // the US on 14 March and 7 November.
    for (now, date, text) in [
        ((2027, 3, 27, 23, 59), "2027-03-28", "Tomorrow"),
        ((2027, 3, 28, 0, 0), "2027-03-29", "Tomorrow"),
        ((2027, 3, 13, 23, 30), "2027-03-15", "2d"),
        ((2027, 10, 30, 0, 0), "2027-11-01", "2d"),
        ((2027, 10, 31, 23, 59), "2027-11-01", "Tomorrow"),
        ((2027, 11, 8, 0, 0), "2027-11-06", "2d ago"),
        ((2027, 1, 1, 0, 0), "2028-01-01", "365d"),
    ] {
        let out = countdown_at(now, json!({ "date": date })).await;
        assert_eq!(texts(&out)[0].0, text, "{now:?} to {date}");
    }
}

#[tokio::test]
async fn countdown_repeats_every_year() {
    for (today, date, text) in [
        // Born long ago: the next birthday, also across new year.
        ((2027, 7, 14), "1990-07-15", "Ann tomorrow"),
        ((2027, 7, 15), "1990-07-15", "Ann today"),
        ((2027, 7, 16), "1990-07-15", "Ann 365d"),
        ((2027, 12, 31), "1990-01-01", "Ann tomorrow"),
        ((2027, 12, 30), "2027-01-02", "Ann 3d"),
        // A first time that is still to come counts to that year.
        ((2027, 1, 1), "2029-01-01", "Ann 731d"),
    ] {
        let s = json!({"name": "Ann", "date": date, "repeat": true});
        assert_eq!(countdown(today, s).await, text, "{today:?} to {date}");
    }
}

#[tokio::test]
async fn countdown_repeats_29_february_on_the_28th_in_other_years() {
    let s = json!({"date": "2024-02-29", "repeat": true});
    for (today, text, day) in [
        ((2027, 2, 27), "Tomorrow", "Sunday 28 February 2027"),
        ((2027, 2, 28), "Today", "Sunday 28 February 2027"),
        ((2027, 3, 1), "365d", "Tuesday 29 February 2028"),
        ((2028, 2, 28), "Tomorrow", "Tuesday 29 February 2028"),
        ((2028, 2, 29), "Today", "Tuesday 29 February 2028"),
        ((2028, 3, 1), "364d", "Wednesday 28 February 2029"),
        ((2100, 2, 28), "Today", "Sunday 28 February 2100"),
    ] {
        let out = countdown_at((today.0, today.1, today.2, 12, 0), s.clone()).await;
        assert_eq!(texts(&out)[0].0, text, "{today:?}");
        assert_eq!(tooltip(&out, 0), day, "{today:?}");
    }
}

#[tokio::test]
async fn countdown_hides_only_when_asked_and_the_date_has_passed() {
    let hidden = |day: u32, repeat: bool| async move {
        let s = json!({"name": "Trip", "date": "2027-07-15", "hide": true, "repeat": repeat});
        countdown_at((2027, 7, day, 0, 0), s).await.hide
    };
    assert_eq!(hidden(14, false).await, None);
    assert_eq!(hidden(15, false).await, None);
    assert_eq!(
        hidden(16, false).await.as_deref(),
        Some("The date has passed")
    );
    // One that repeats never passes.
    assert_eq!(hidden(16, true).await, None);
    let off = json!({"name": "Trip", "date": "2027-07-15", "hide": false});
    assert_eq!(countdown((2027, 7, 16), off).await, "Trip 1d ago");
}

#[tokio::test]
async fn countdown_keeps_the_days_next_to_a_long_name() {
    let name = "Ünal's \u{1f382} ".repeat(150);
    let s = json!({"name": name, "date": "2027-07-15"});
    let out = countdown_at((2027, 1, 2, 12, 0), s).await;
    let text = &texts(&out)[0].0;
    assert!(text.ends_with("\u{2026} 194d"), "{text}");
    assert!(tooltip(&out, 0).ends_with("\nThursday 15 July 2027"));
}

#[tokio::test]
async fn countdown_tooltip_and_the_real_clock() {
    let s = json!({"name": "Summer holiday", "date": "2027-07-15"});
    let out = countdown_at((2027, 1, 2, 12, 0), s).await;
    assert_eq!(tooltip(&out, 0), "Summer holiday\nThursday 15 July 2027");
    // Without the fixed clock: a day long ago.
    let w = Installed::new();
    let s = json!({"date": "2000-01-01"});
    let out = w.run("countdown", s, FakeHttp::with(&[])).await.unwrap();
    assert!(texts(&out)[0].0.ends_with("d ago"), "{out:?}");
}
