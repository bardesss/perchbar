//! Each bundled template runs in the real sandbox against a fake HTTP client.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};

use perchbar::display::{Block, Color, Output};
use perchbar::logbook::LogBook;
use perchbar::manifest::{self, Manifest};
use perchbar::sandbox::{
    self, HttpClient, HttpError, HttpFuture, HttpRequest, HttpResponse, Limits, RunContext,
    RunError,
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
}

impl Installed {
    fn new() -> Installed {
        let dir = tempfile::tempdir().unwrap();
        setup::install_bundled(&dir.path().join("widgets")).unwrap();
        Installed { dir }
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
        http: Arc<FakeHttp>,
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
            logbook: LogBook::default(),
            redactor: Default::default(),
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
            Err(RunError::Script(m)) => {
                assert!(
                    m.contains("Coinbase sent no price for BTC-USD"),
                    "{body}: {m}"
                )
            }
            other => panic!("{body}: expected Script error, got {other:?}"),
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
        Err(RunError::Script(m)) => assert!(m.contains("Mars/Base"), "{m}"),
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
            Err(RunError::Script(m)) => assert!(m.contains(message), "{m}"),
            other => panic!("{message}: expected Script error, got {other:?}"),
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
    assert_eq!(ids, ["bitcoin-price", "world-clock", "current-weather"]);
    for id in ids {
        let dir = w.widget_dir(id);
        let m = manifest::load(&dir).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert_eq!(m.id, id);
        assert!(line_count(&dir.join("widget.js")) < 60, "{id}/widget.js");
        let readme = line_count(&dir.join("README.md"));
        assert!(
            (5..=10).contains(&readme),
            "{id}/README.md has {readme} lines"
        );
    }
}
