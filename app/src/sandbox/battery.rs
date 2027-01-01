//! What a widget with the `battery` permission can ask: the list its run
//! started with.

use rquickjs::{Ctx, Function};
use serde_json::json;

use crate::battery::{Device, Kind};

/// Installs the hidden `__host_battery_devices() -> json`.
pub fn install(ctx: &Ctx<'_>, devices: &[Device]) -> rquickjs::Result<()> {
    let list = devices
        .iter()
        .map(|d| json!({ "name": d.name, "kind": kind(d.kind), "level": d.level }));
    let list = list.collect::<serde_json::Value>().to_string();
    let devices = Function::new(ctx.clone(), move || list.clone())?;
    ctx.globals().set("__host_battery_devices", devices)
}

fn kind(kind: Kind) -> &'static str {
    match kind {
        Kind::Headset => "headset",
        Kind::Mouse => "mouse",
        Kind::Keyboard => "keyboard",
        Kind::Controller => "controller",
        Kind::Other => "other",
    }
}

#[cfg(test)]
mod tests {
    use crate::battery::fake::device;
    use crate::battery::{Device, Kind};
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

    /// What `body` returns. Without `devices` the widget may not see them.
    async fn run(body: &str, devices: Option<Vec<Device>>) -> Value {
        let dir = tempfile::tempdir().unwrap();
        let script = format!(
            "export default async (input) => {{
               const {{ battery }} = input;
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
                battery: devices.is_some(),
                ..Default::default()
            },
            logbook: LogBook::default(),
            redactor: Default::default(),
            action: None,
            media: None,
            battery: devices,
            load: None,
        })
        .await
        .unwrap();
        let stored = std::fs::read_to_string(storage_path).unwrap();
        serde_json::from_str::<Value>(&stored).unwrap()["result"].clone()
    }

    #[tokio::test]
    async fn a_widget_gets_the_name_kind_and_level_and_nothing_else() {
        let devices = vec![
            device("Ann's \"Buds\"", Kind::Headset, 80),
            device("K", Kind::Keyboard, 0),
            device("M", Kind::Mouse, 5),
            device("C", Kind::Controller, 100),
            device("P", Kind::Other, 42),
        ];
        let got = run("return battery.devices();", Some(devices)).await;
        let want = json!([
            {"name": "Ann's \"Buds\"", "kind": "headset", "level": 80},
            {"name": "K", "kind": "keyboard", "level": 0},
            {"name": "M", "kind": "mouse", "level": 5},
            {"name": "C", "kind": "controller", "level": 100},
            {"name": "P", "kind": "other", "level": 42},
        ]);
        assert_eq!(got, want);
    }

    #[tokio::test]
    async fn nothing_connected_is_an_empty_list() {
        assert_eq!(
            run("return battery.devices();", Some(Vec::new())).await,
            json!([])
        );
    }

    #[tokio::test]
    async fn without_the_permission_there_is_no_battery() {
        let body = "return [typeof battery, 'battery' in input, typeof __host_battery_devices];";
        assert_eq!(
            run(body, None).await,
            json!(["undefined", false, "undefined"])
        );
        let body = "return [typeof battery, typeof __host_battery_devices, typeof input.media];";
        let got = run(body, Some(Vec::new())).await;
        assert_eq!(got, json!(["object", "undefined", "undefined"]));
    }

    #[tokio::test]
    async fn a_widget_changes_only_its_own_copy() {
        let body = "battery.devices()[0].level = 1; return battery.devices()[0].level;";
        let got = run(body, Some(vec![device("M", Kind::Mouse, 60)])).await;
        assert_eq!(got, json!(60));
    }
}
