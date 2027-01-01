//! What a widget with the `load` permission can ask: the reading its run
//! started with, and how busy and how warm the graphics are.

use rquickjs::promise::Promised;
use rquickjs::{Ctx, Function};
use serde_json::json;

use super::LoadRun;

/// Installs the hidden `__host_load_now() -> json`, `__host_load_graphics()
/// -> Promise<json>` and `__host_load_temperature() -> Promise<json>`.
pub fn install(ctx: &Ctx<'_>, load: LoadRun) -> rquickjs::Result<()> {
    let LoadRun { reading, source } = load;
    let now = json!({
        "cpu": reading.cpu,
        "memory": reading.memory.map(|m| json!({ "used": m.used, "total": m.total })),
        "network": reading.network.map(|n| json!({ "down": n.down, "up": n.up })),
        "disk": reading.disk,
        "past": {
            "cpu": reading.past.cpu,
            "memory": reading.past.memory,
            "disk": reading.past.disk,
        },
    });
    let now = now.to_string();
    let now = Function::new(ctx.clone(), move || now.clone())?;
    ctx.globals().set("__host_load_now", now)?;
    let of = source.clone();
    let graphics = Function::new(ctx.clone(), move || {
        let read = of.graphics();
        Promised(async move {
            let card = read.await;
            let card = card.map(|g| json!({ "busy": g.busy, "past": g.past }));
            Ok::<_, rquickjs::Error>(json!(card).to_string())
        })
    })?;
    ctx.globals().set("__host_load_graphics", graphics)?;
    let temperature = Function::new(ctx.clone(), move || {
        let read = source.graphics_temperature();
        Promised(async move { Ok::<_, rquickjs::Error>(json!(read.await).to_string()) })
    })?;
    ctx.globals().set("__host_load_temperature", temperature)
}

#[cfg(test)]
mod tests {
    use crate::load::fake::FakeLoad;
    use crate::load::{Graphics, Memory, Network, Past, Reading};
    use crate::logbook::LogBook;
    use crate::manifest::{Manifest, Permissions};
    use crate::sandbox::{self, HttpClient, HttpFuture, HttpRequest, LoadRun, RunContext};
    use serde_json::{json, Value};
    use std::sync::Arc;

    struct NoHttp;
    impl HttpClient for NoHttp {
        fn send(&self, _req: HttpRequest) -> HttpFuture<'_> {
            Box::pin(std::future::pending())
        }
    }

    /// What `body` returns. Without `reading` the widget may not see it.
    async fn run(body: &str, reading: Option<Reading>) -> Value {
        run_with(body, reading, Arc::default()).await
    }

    async fn run_with(body: &str, reading: Option<Reading>, source: Arc<FakeLoad>) -> Value {
        let dir = tempfile::tempdir().unwrap();
        let script = format!(
            "export default async (input) => {{
               const {{ load }} = input;
               input.storage.set('result', await (async () => {{ {body} }})());
               return {{ blocks: [] }};
             }}"
        );
        std::fs::write(dir.path().join("widget.js"), script).unwrap();
        let manifest: Manifest = serde_json::from_value(json!({
            "id": "test", "name": "Test", "formatVersion": 1
        }))
        .unwrap();
        let storage_path = dir.path().join("inst-1.json");
        sandbox::run(RunContext {
            manifest: Arc::new(manifest),
            widget_dir: dir.path().to_path_buf(),
            instance_id: "inst-1".into(),
            settings: Default::default(),
            http: Arc::new(NoHttp),
            storage_path: storage_path.clone(),
            limits: Default::default(),
            permissions: Permissions {
                load: reading.is_some(),
                ..Default::default()
            },
            logbook: LogBook::default(),
            redactor: Default::default(),
            action: None,
            media: None,
            battery: None,
            load: reading.map(|reading| LoadRun { reading, source }),
        })
        .await
        .unwrap();
        let stored = std::fs::read_to_string(storage_path).unwrap();
        serde_json::from_str::<Value>(&stored).unwrap()["result"].clone()
    }

    fn busy() -> Reading {
        Reading {
            cpu: Some(0.25),
            memory: Some(Memory {
                used: 20_000_000_000,
                total: 34_359_738_368,
            }),
            network: Some(Network {
                down: 1_500_000.5,
                up: 0.5,
            }),
            disk: Some(0.75),
            past: Past {
                cpu: vec![0.5, 0.25],
                memory: vec![0.5],
                disk: vec![0.75],
            },
        }
    }

    #[tokio::test]
    async fn a_widget_gets_the_totals_and_nothing_else() {
        let got = run("return load.now();", Some(busy())).await;
        let want = json!({
            "cpu": 0.25,
            "memory": {"used": 20_000_000_000u64, "total": 34_359_738_368u64},
            "network": {"down": 1_500_000.5, "up": 0.5},
            "disk": 0.75,
            "past": {"cpu": [0.5, 0.25], "memory": [0.5], "disk": [0.75]},
        });
        assert_eq!(got, want);
        let same = "JSON.stringify(load.now()) === JSON.stringify(load.now())";
        assert_eq!(run(&format!("return {same};"), Some(busy())).await, true);
    }

    #[tokio::test]
    async fn what_is_not_known_is_null() {
        let got = run("return load.now();", Some(Reading::default())).await;
        let none = json!({
            "cpu": null, "memory": null, "network": null, "disk": null,
            "past": {"cpu": [], "memory": [], "disk": []},
        });
        assert_eq!(got, none);
    }

    #[tokio::test]
    async fn without_the_permission_there_is_no_load() {
        let body = "return [typeof load, 'load' in input, typeof __host_load_temperature];";
        let got = run(body, None).await;
        assert_eq!(got, json!(["undefined", false, "undefined"]));
        let body =
            "return [typeof load, typeof __host_load_graphics, typeof __host_load_temperature];";
        let got = run(body, Some(busy())).await;
        assert_eq!(got, json!(["object", "undefined", "undefined"]));
    }

    #[tokio::test]
    async fn a_widget_changes_only_its_own_copy() {
        let body = "load.now().memory.used = 1; return load.now().memory.used;";
        assert_eq!(run(body, Some(busy())).await, json!(20_000_000_000u64));
    }

    #[tokio::test]
    async fn the_graphics_are_asked_for_only_by_the_widget() {
        let source: Arc<FakeLoad> = Arc::default();
        let asked = || {
            source
                .graphics_asked
                .load(std::sync::atomic::Ordering::SeqCst)
        };
        run_with("return load.now();", Some(busy()), source.clone()).await;
        assert_eq!(asked(), 0);

        let body = "return await load.graphics();";
        let got = run_with(body, Some(busy()), source.clone()).await;
        assert_eq!(got, Value::Null, "not known");
        *source.graphics.lock().unwrap() = Some(Graphics {
            busy: 0.5,
            past: vec![0.25, 0.5],
        });
        let got = run_with(body, Some(busy()), source.clone()).await;
        assert_eq!(got, json!({"busy": 0.5, "past": [0.25, 0.5]}));
        assert_eq!(asked(), 2);
    }

    #[tokio::test]
    async fn the_temperature_is_asked_for_only_by_the_widget() {
        let source: Arc<FakeLoad> = Arc::default();
        let body = "return [load.now().cpu, await load.graphics()];";
        run_with(body, Some(busy()), source.clone()).await;
        let asked = &source.temperature_asked;
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 0);

        let body = "return [await load.graphicsTemperature()];";
        let got = run_with(body, Some(busy()), source.clone()).await;
        assert_eq!(got, json!([null]));
        *source.temperature.lock().unwrap() = Some(53.5);
        let got = run_with(body, Some(busy()), source.clone()).await;
        assert_eq!(got, json!([53.5]));
    }
}
