//! The PC Load widget in the real sandbox, with figures of the test.

use std::path::Path;
use std::sync::Arc;

use serde_json::{json, Map, Value};

use perchbar::display::{Block, Color, Output};
use perchbar::load::{Memory, Network, Reading};
use perchbar::logbook::LogBook;
use perchbar::manifest::Manifest;
use perchbar::sandbox::{self, HttpClient, HttpFuture, HttpRequest, Limits, RunContext};

const SCRIPT: &str = include_str!("../../widgets/pc-load/widget.js");
const MANIFEST: &str = include_str!("../../widgets/pc-load/widget.json");

struct NoHttp;
impl HttpClient for NoHttp {
    fn send(&self, _req: HttpRequest) -> HttpFuture<'_> {
        panic!("the widget contacts no websites");
    }
}

/// The reading in the JSON that the widget gets.
fn reading(json: &Value) -> Reading {
    Reading {
        cpu: json["cpu"].as_f64(),
        memory: json["memory"].as_object().map(|m| Memory {
            used: m["used"].as_f64().unwrap() as u64,
            total: m["total"].as_f64().unwrap() as u64,
        }),
        network: json["network"].as_object().map(|n| Network {
            down: n["down"].as_f64().unwrap(),
            up: n["up"].as_f64().unwrap(),
        }),
    }
}

async fn run(load: Value, settings: Value) -> Output {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("widget.js"), SCRIPT).unwrap();
    let shipped: Value = serde_json::from_str(MANIFEST).unwrap();
    let fields = shipped["settings"].as_array().unwrap();
    let mut all: Map<String, Value> = fields
        .iter()
        .map(|f| (f["key"].as_str().unwrap().into(), f["default"].clone()))
        .collect();
    all.extend(settings.as_object().unwrap().clone());
    let manifest: Manifest =
        serde_json::from_value(json!({"id": "x", "name": "X", "formatVersion": 1})).unwrap();
    sandbox::run(RunContext {
        manifest: Arc::new(manifest),
        widget_dir: dir.path().to_path_buf(),
        instance_id: "inst-00000001".into(),
        settings: all,
        http: Arc::new(NoHttp),
        storage_path: Path::new(dir.path()).join("storage.json"),
        limits: Limits::default(),
        permissions: Default::default(),
        logbook: LogBook::default(),
        redactor: Default::default(),
        action: None,
        media: None,
        battery: None,
        load: Some(reading(&load)),
    })
    .await
    .unwrap()
}

const GB: f64 = 1_073_741_824.0;

fn usual() -> Value {
    json!({
        "cpu": 0.24,
        "memory": { "used": 18.5 * GB, "total": 32.0 * GB },
        "network": { "down": 4_000_000, "up": 112_500 },
    })
}

/// The texts from left to right, and the value and color of each bar.
fn shown(out: &Output) -> (Vec<String>, Vec<(f64, Color)>) {
    let (mut texts, mut bars) = (Vec::new(), Vec::new());
    for block in &out.frames[0].blocks {
        let parts = match block {
            Block::Stack { top, bottom } => vec![&**top, &**bottom],
            other => vec![other],
        };
        for part in parts {
            match part {
                Block::Text { value, .. } => texts.push(value.clone()),
                Block::Bar { value, color, .. } => bars.push((*value, *color)),
                other => panic!("{other:?}"),
            }
        }
    }
    (texts, bars)
}

fn texts(out: &Output) -> Vec<String> {
    shown(out).0
}

#[tokio::test]
async fn shows_all_three_side_by_side() {
    let out = run(usual(), json!({})).await;
    assert_eq!(out.frames.len(), 1);
    let (texts, bars) = shown(&out);
    assert_eq!(texts, ["CPU 24%", "RAM 58%", "↓ 32 Mbps", "↑ 0.9 Mbps"]);
    assert_eq!(bars, [(0.24, Color::Accent), (18.5 / 32.0, Color::Accent)]);
    assert_eq!(
        out.frames[0].tooltip.as_deref(),
        Some("Processor: 24%\nMemory: 18.5 of 32.0 GB\nNetwork: ↓ 32 Mbps, ↑ 0.9 Mbps")
    );
}

#[tokio::test]
async fn its_width_does_not_depend_on_the_figures() {
    let widths = |out: &Output| -> Vec<Option<u32>> {
        let blocks = out.frames[0].blocks.iter();
        let tops = blocks.map(|b| match b {
            Block::Stack { top, .. } => &**top,
            other => panic!("{other:?}"),
        });
        tops.map(|b| match b {
            Block::Text { width, .. } => *width,
            other => panic!("{other:?}"),
        })
        .collect()
    };
    let usual = widths(&run(usual(), json!({})).await);
    assert_eq!(usual.len(), 3);
    assert!(usual.iter().all(Option::is_some));
    let nothing = json!({ "cpu": null, "memory": null, "network": null });
    assert_eq!(widths(&run(nothing, json!({})).await), usual);
}

#[tokio::test]
async fn warns_from_ninety_percent() {
    let load = |cpu: f64, used: f64| json!({ "cpu": cpu, "memory": { "used": used, "total": 100 }, "network": null });
    let colors = |out: Output| shown(&out).1.into_iter().map(|b| b.1).collect::<Vec<_>>();
    let out = run(load(0.9, 89.0), json!({})).await;
    assert_eq!(colors(out), [Color::Warn, Color::Accent]);
    let out = run(load(0.89, 90.0), json!({})).await;
    assert_eq!(colors(out), [Color::Accent, Color::Warn]);
    // What reads as 90% warns too.
    let out = run(load(0.896, 10.0), json!({})).await;
    assert_eq!(texts(&out)[0], "CPU 90%");
    assert_eq!(colors(out)[0], Color::Warn);
}

#[tokio::test]
async fn each_figure_can_be_left_out() {
    let only = |processor: bool, memory: bool, network: bool| {
        run(
            usual(),
            json!({ "processor": processor, "memory": memory, "network": network }),
        )
    };
    let out = only(true, false, false).await;
    assert_eq!(texts(&out), ["CPU 24%"]);
    assert_eq!(out.frames[0].tooltip.as_deref(), Some("Processor: 24%"));
    assert_eq!(texts(&only(false, true, false).await), ["RAM 58%"]);
    let network = only(false, false, true).await;
    assert_eq!(texts(&network), ["↓ 32 Mbps", "↑ 0.9 Mbps"]);

    let none = only(false, false, false).await;
    assert_eq!(texts(&none), ["PC load"]);
    let tooltip = none.frames[0].tooltip.as_deref();
    assert_eq!(tooltip, Some("Turn on a figure in the settings"));
}

#[tokio::test]
async fn speeds_are_short_in_both_units() {
    // Bytes per second, then what it reads in Mbps and in MB/s.
    for (bytes, mbps, mb) in [
        (0.0, "0 Mbps", "0 MB/s"),
        (1_000.0, "0 Mbps", "0 MB/s"),
        (12_500.0, "0.1 Mbps", "0 MB/s"),
        (125_000.0, "1 Mbps", "0.1 MB/s"),
        (1_245_000.0, "10 Mbps", "1.2 MB/s"),
        (4_000_000.0, "32 Mbps", "4 MB/s"),
        (124_960_000.0, "1 Gbps", "125 MB/s"),
        (312_500_000.0, "2.5 Gbps", "313 MB/s"),
        (1_250_000_000.0, "10 Gbps", "1.3 GB/s"),
    ] {
        let load = json!({ "cpu": null, "memory": null, "network": { "down": bytes, "up": 0 } });
        for (unit, text) in [("Mbps", mbps), ("MB/s", mb)] {
            let settings = json!({ "processor": false, "memory": false, "unit": unit });
            let out = run(load.clone(), settings).await;
            assert_eq!(texts(&out)[0], format!("↓ {text}"), "{bytes} in {unit}");
        }
    }
}

#[tokio::test]
async fn what_windows_does_not_tell_is_a_dash() {
    let nothing = json!({ "cpu": null, "memory": null, "network": null });
    let out = run(nothing, json!({})).await;
    let (texts, bars) = shown(&out);
    assert_eq!(texts, ["CPU –", "RAM –", "↓ –", "↑ –"]);
    assert_eq!(bars, [(0.0, Color::Accent), (0.0, Color::Accent)]);
    assert_eq!(
        out.frames[0].tooltip.as_deref(),
        Some("Processor: unknown\nMemory: unknown\nNetwork: unknown")
    );
    let offline = json!({ "cpu": 0.5, "memory": { "used": 1, "total": 2 }, "network": null });
    let out = run(offline, json!({ "processor": false, "memory": false })).await;
    let tooltip = out.frames[0].tooltip.as_deref();
    assert_eq!(tooltip, Some("Network: no connection"));
}
