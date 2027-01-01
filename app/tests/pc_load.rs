//! The PC Load widget in the real sandbox, with figures of the test.

use std::path::Path;
use std::sync::Arc;

use serde_json::{json, Map, Value};

use perchbar::display::{Block, Color, Output};
use perchbar::load::{
    Graphics, Load, Memory, Network, Past, Read, ReadGraphics, ReadTemperature, Reading,
};
use perchbar::logbook::LogBook;
use perchbar::manifest::Manifest;
use perchbar::sandbox::{self, HttpClient, HttpFuture, HttpRequest, Limits, LoadRun, RunContext};

const SCRIPT: &str = include_str!("../../widgets/pc-load/widget.js");
const MANIFEST: &str = include_str!("../../widgets/pc-load/widget.json");

struct NoHttp;
impl HttpClient for NoHttp {
    fn send(&self, _req: HttpRequest) -> HttpFuture<'_> {
        panic!("the widget contacts no websites");
    }
}

/// Only asked for the graphics and their temperature: `None` when the widget
/// must not ask.
struct Card(Option<Option<Graphics>>, Option<Option<f64>>);
impl Load for Card {
    fn read(&self) -> Read {
        unreachable!("the run has its reading already")
    }
    fn graphics(&self) -> ReadGraphics {
        let card = self.0.clone().expect("the graphics are not shown");
        Box::pin(async move { card })
    }
    fn graphics_temperature(&self) -> ReadTemperature {
        let celsius = self.1.expect("the temperature is not shown");
        Box::pin(async move { celsius })
    }
}

fn past(json: &Value) -> Vec<f64> {
    let values = json.as_array().into_iter().flatten();
    values.map(|v| v.as_f64().unwrap()).collect()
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
        disk: json["disk"].as_f64(),
        past: Past {
            cpu: past(&json["past"]["cpu"]),
            memory: past(&json["past"]["memory"]),
            disk: past(&json["past"]["disk"]),
        },
    }
}

async fn run(load: Value, settings: Value) -> Output {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("widget.js"), SCRIPT).unwrap();
    let warm = settings["temperature"] == true;
    let warm = warm.then(|| load["temperature"].as_f64());
    let card = settings["graphics"] == true;
    let card = card.then(|| {
        load["graphics"].as_f64().map(|busy| Graphics {
            busy,
            past: past(&load["past"]["graphics"]),
        })
    });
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
        load: Some(LoadRun {
            reading: reading(&load),
            source: Arc::new(Card(card, warm)),
        }),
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

/// All that the widget can show, with the past of the last runs.
fn everything() -> Value {
    json!({
        "cpu": 0.24,
        "memory": { "used": 16.0 * GB, "total": 32.0 * GB },
        "network": { "down": 0, "up": 0 },
        "disk": 0.03,
        "graphics": 0.44,
        "past": {
            "cpu": [0.1, 0.24],
            "memory": [0.5],
            "disk": [0.0, 0.95, 0.03],
            "graphics": [0.4, 0.44],
        },
    })
}

#[tokio::test]
async fn the_graphics_and_the_disk_are_extra() {
    let on = json!({ "graphics": true, "disk": true });
    let out = run(everything(), on.clone()).await;
    let (texts, bars) = shown(&out);
    let want = [
        "CPU 24%",
        "RAM 50%",
        "GPU 44%",
        "DISK 3%",
        "↓ 0 Mbps",
        "↑ 0 Mbps",
    ];
    assert_eq!(texts, want);
    let bars: Vec<f64> = bars.into_iter().map(|b| b.0).collect();
    assert_eq!(bars, [0.24, 0.5, 0.44, 0.03]);
    assert_eq!(
        out.frames[0].tooltip.as_deref(),
        Some(
            "Processor: 24%\nMemory: 16.0 of 32.0 GB\nGraphics: 44%\nDisk: 3%\n\
             Network: ↓ 0 Mbps, ↑ 0 Mbps"
        )
    );
    // No graphics, and no disk that tells.
    let out = run(usual(), on).await;
    assert_eq!(shown(&out).0[2..4], ["GPU –", "DISK –"]);
    let tooltip = out.frames[0].tooltip.as_deref().unwrap();
    assert!(tooltip.contains("\nGraphics: unknown\nDisk: unknown\n"));
}

#[tokio::test]
async fn the_temperature_of_the_graphics_is_extra() {
    let only =
        json!({ "processor": false, "memory": false, "network": false, "temperature": true });
    let show = async |celsius: Value, degrees: &str| {
        let mut settings = only.clone();
        settings["degrees"] = json!(degrees);
        let out = run(json!({ "temperature": celsius }), settings).await;
        let tooltip = out.frames[0].tooltip.clone().unwrap();
        (shown(&out).0.join(" "), tooltip)
    };
    let want = |text: &str, tooltip: &str| {
        (
            format!("GPU {text}"),
            format!("Graphics temperature: {tooltip}"),
        )
    };
    assert_eq!(show(json!(53.6), "°C").await, want("54 °C", "54 °C"));
    assert_eq!(show(json!(53.6), "°F").await, want("128 °F", "128 °F"));
    assert_eq!(show(Value::Null, "°C").await, want("–", "unknown"));
}

#[tokio::test]
async fn it_can_show_the_last_minute_as_lines() {
    let settings = json!({ "graphics": true, "disk": true, "style": "Lines", "network": false });
    let out = run(everything(), settings.clone()).await;
    let lines = |out: &Output| -> Vec<(Vec<f64>, Color)> {
        let blocks = out.frames[0].blocks.iter();
        let bottoms = blocks.map(|b| match b {
            Block::Stack { bottom, .. } => &**bottom,
            other => panic!("{other:?}"),
        });
        let line = |b: &Block| match b {
            Block::Spark {
                values,
                color,
                width,
                min: Some(0.0),
                max: Some(1.0),
                points: Some(30),
            } => {
                assert!(width.is_some(), "the size of a bar");
                (values.clone(), *color)
            }
            other => panic!("not on a scale of its own: {other:?}"),
        };
        bottoms.map(line).collect()
    };
    let calm = |v: &[f64]| (v.to_vec(), Color::Accent);
    let want = [
        calm(&[0.1, 0.24]),
        // One reading is no line yet.
        calm(&[0.5, 0.5]),
        calm(&[0.4, 0.44]),
        // The color is about now.
        calm(&[0.0, 0.95, 0.03]),
    ];
    assert_eq!(lines(&out), want);
    // What is not known is an empty line, so the widget keeps its size.
    let nothing = json!({ "cpu": null, "memory": null, "network": null });
    let out = run(nothing, settings).await;
    assert_eq!(lines(&out), vec![calm(&[0.0, 0.0]); 4]);
}

#[tokio::test]
async fn the_percentage_to_warn_at_is_yours() {
    let colors = async |warn: Value| {
        let out = run(everything(), json!({ "graphics": true, "warn": warn })).await;
        let bars = shown(&out).1.into_iter();
        bars.map(|b| b.1 == Color::Warn).collect::<Vec<_>>()
    };
    assert_eq!(colors(json!(44)).await, [false, true, true]);
    assert_eq!(colors(json!(24)).await, [true, true, true]);
    assert_eq!(colors(json!(101)).await, [false, false, false]);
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
