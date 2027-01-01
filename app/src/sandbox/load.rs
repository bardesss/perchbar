//! What a widget with the `load` permission can ask: the reading its run
//! started with.

use rquickjs::{Ctx, Function};
use serde_json::json;

use crate::load::Reading;

/// Installs the hidden `__host_load_now() -> json`.
pub fn install(ctx: &Ctx<'_>, reading: Reading) -> rquickjs::Result<()> {
    let _ = (reading, json!(0));
    let now = json!({
        "cpu": reading.cpu,
        "memory": reading.memory.map(|m| json!({ "used": m.used, "total": m.total })),
        "network": reading.network.map(|n| json!({ "down": n.down, "up": n.up })),
    });
    let now = now.to_string();
    let now = Function::new(ctx.clone(), move || now.clone())?;
    ctx.globals().set("__host_load_now", now)
}

#[cfg(test)]
mod tests {
    use crate::load::{Memory, Network, Reading};
    use crate::logbook::LogBook;
    use crate::manifest::{Manifest, Permissions};
    use crate::sandbox::{self, HttpClient, HttpFuture, HttpRequest, RunContext};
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
        let dir = tempfile::tempdir().unwrap();
        let script = format!(
            "export default async (input) => {{
               const {{ load }} = input;
               input.storage.set('result', (() => {{ {body} }})());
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
            load: reading,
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
        }
    }

    #[tokio::test]
    async fn a_widget_gets_the_totals_and_nothing_else() {
        let got = run("return load.now();", Some(busy())).await;
        let want = json!({
            "cpu": 0.25,
            "memory": {"used": 20_000_000_000u64, "total": 34_359_738_368u64},
            "network": {"down": 1_500_000.5, "up": 0.5},
        });
        assert_eq!(got, want);
        let same = "JSON.stringify(load.now()) === JSON.stringify(load.now())";
        assert_eq!(run(&format!("return {same};"), Some(busy())).await, true);
    }

    #[tokio::test]
    async fn what_is_not_known_is_null() {
        let got = run("return load.now();", Some(Reading::default())).await;
        assert_eq!(got, json!({"cpu": null, "memory": null, "network": null}));
    }

    #[tokio::test]
    async fn without_the_permission_there_is_no_load() {
        let body = "return [typeof load, 'load' in input, typeof __host_load_now];";
        let got = run(body, None).await;
        assert_eq!(got, json!(["undefined", false, "undefined"]));
        let body = "return [typeof load, typeof __host_load_now, typeof input.battery];";
        let got = run(body, Some(busy())).await;
        assert_eq!(got, json!(["object", "undefined", "undefined"]));
    }

    #[tokio::test]
    async fn a_widget_changes_only_its_own_copy() {
        let body = "load.now().memory.used = 1; return load.now().memory.used;";
        assert_eq!(run(body, Some(busy())).await, json!(20_000_000_000u64));
    }
}
