//! Keeps `docs/making-widgets.md` in step with the code: its example runs in
//! the real sandbox, and every manifest field and setting kind is in it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};

use perchbar::display::{self, Block, Output};
use perchbar::logbook::LogBook;
use perchbar::manifest;
use perchbar::sandbox::{
    self, HttpClient, HttpFuture, HttpRequest, HttpResponse, Limits, RunContext, RunError,
};

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(path)
}

/// Reads a repo file; Git may check it out with CRLF.
fn read(path: &str) -> String {
    std::fs::read_to_string(repo(path))
        .unwrap()
        .replace("\r\n", "\n")
}

/// The contents of the guide's code blocks in `lang`, in order.
fn code_blocks(lang: &str) -> Vec<String> {
    let guide = read("docs/making-widgets.md");
    guide
        .split(&format!("```{lang}\n"))
        .skip(1)
        .map(|rest| rest.split("```").next().unwrap().to_string())
        .collect()
}

/// Answers every request with `body` and records the URLs.
struct FakeHttp {
    status: u16,
    body: String,
    urls: Mutex<Vec<String>>,
}

impl FakeHttp {
    fn new(status: u16, body: &str) -> Arc<FakeHttp> {
        Arc::new(FakeHttp {
            status,
            body: body.into(),
            urls: Mutex::default(),
        })
    }
}

impl HttpClient for FakeHttp {
    fn send(&self, req: HttpRequest) -> HttpFuture<'_> {
        self.urls.lock().unwrap().push(req.url);
        let resp = HttpResponse {
            status: self.status,
            headers: Vec::new(),
            body: self.body.clone(),
        };
        Box::pin(async move { Ok(resp) })
    }
}

/// Loads the folder as Perchbar does and runs it with its default settings.
async fn run(dir: &Path, http: Arc<FakeHttp>) -> Result<Output, RunError> {
    let data = tempfile::tempdir().unwrap();
    click(dir, http, data.path(), None).await
}

/// The same, with the storage in `data` and for a click that sends `action`.
async fn click(
    dir: &Path,
    http: Arc<FakeHttp>,
    data: &Path,
    action: Option<&str>,
) -> Result<Output, RunError> {
    let m = manifest::load(dir).unwrap();
    let settings: Map<String, Value> = m
        .settings
        .iter()
        .filter_map(|f| f.default.clone().map(|d| (f.key.clone(), d)))
        .collect();
    sandbox::run(RunContext {
        permissions: m.permissions.clone(),
        manifest: Arc::new(m),
        widget_dir: dir.to_path_buf(),
        instance_id: "inst-00000001".into(),
        settings,
        http,
        storage_path: data.join("inst-00000001.json"),
        limits: Limits::default(),
        logbook: LogBook::default(),
        redactor: Default::default(),
        action: action.map(String::from),
        media: None,
    })
    .await
}

fn texts(out: &Output) -> Vec<&str> {
    out.frames[0]
        .blocks
        .iter()
        .filter_map(|b| match b {
            Block::Text { value, .. } => Some(value.as_str()),
            _ => None,
        })
        .collect()
}

const EXAMPLE: &str = "docs/examples/outside-temperature";
/// The part of a real Open-Meteo answer the example uses.
const ANSWER: &str = r#"{"current":{"time":"2026-12-30T11:15","temperature_2m":10.3}}"#;

#[tokio::test]
async fn first_version_in_the_guide_says_hello() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("widget.json"), &code_blocks("json")[0]).unwrap();
    std::fs::write(dir.path().join("widget.js"), &code_blocks("js")[0]).unwrap();
    let out = run(dir.path(), FakeHttp::new(200, "")).await.unwrap();
    assert_eq!(texts(&out), ["Hello"]);
}

#[test]
fn second_version_in_the_guide_is_the_example_folder() {
    assert_eq!(
        code_blocks("json")[1],
        read(&format!("{EXAMPLE}/widget.json"))
    );
    assert_eq!(code_blocks("js")[1], read(&format!("{EXAMPLE}/widget.js")));
}

#[tokio::test]
async fn example_shows_the_temperature() {
    let http = FakeHttp::new(200, ANSWER);
    let out = run(&repo(EXAMPLE), http.clone()).await.unwrap();
    assert_eq!(texts(&out), ["10°C", "Amsterdam"]);
    let tooltip = out.frames[0].tooltip.as_deref().unwrap();
    assert!(
        tooltip.starts_with("Amsterdam: 10.3°C, updated "),
        "{tooltip}"
    );
    assert_eq!(
        *http.urls.lock().unwrap(),
        ["https://api.open-meteo.com/v1/forecast?latitude=52.37&longitude=4.89&current=temperature_2m"]
    );
}

#[tokio::test]
async fn example_explains_a_bad_answer() {
    for (status, body, message) in [
        (500, "", "Open-Meteo returned HTTP 500"),
        (200, "{}", "Open-Meteo sent no temperature"),
    ] {
        let err = run(&repo(EXAMPLE), FakeHttp::new(status, body))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains(message), "{err}");
    }
}

#[tokio::test]
async fn the_button_example_counts() {
    let code = code_blocks("js")
        .into_iter()
        .find(|c| c.contains("action:"))
        .expect("an example with buttons");
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("widget.json"), &code_blocks("json")[0]).unwrap();
    std::fs::write(dir.path().join("widget.js"), code).unwrap();
    let data = tempfile::tempdir().unwrap();
    for (action, count, less_disabled) in [
        (None, "0", true),
        (Some("add"), "1", false),
        (Some("add"), "2", false),
        (None, "2", false),
        (Some("less"), "1", false),
        (Some("less"), "0", true),
        // A click that was already waiting.
        (Some("less"), "0", true),
    ] {
        let out = click(dir.path(), FakeHttp::new(200, ""), data.path(), action)
            .await
            .unwrap();
        assert_eq!(texts(&out), [count], "after {action:?}");
        let mut buttons = out.frames[0].blocks.iter().filter_map(Block::button);
        let less = buttons.find(|b| b.action == "less").unwrap();
        assert_eq!(less.disabled, less_disabled, "after {action:?}");
    }
}

/// The JSON examples of a returned value are accepted as they are.
#[test]
fn return_values_in_the_guide_are_valid() {
    let returned: Vec<Value> = code_blocks("json")
        .iter()
        .filter_map(|b| serde_json::from_str::<Value>(b).ok())
        .filter(|v| v.get("blocks").is_some() || v.get("frames").is_some())
        .collect();
    assert_eq!(returned.len(), 3);
    for v in returned {
        display::parse(v).unwrap();
    }
}

#[test]
fn guide_names_every_manifest_field_and_setting_kind() {
    let schema: Value = serde_json::from_str(&read("schema/widget.schema.json")).unwrap();
    let guide = read("docs/making-widgets.md");
    let field = &schema["$defs"]["settingField"]["properties"];
    let keys = |v: &Value| -> Vec<String> { v.as_object().unwrap().keys().cloned().collect() };
    let kinds = field["kind"]["enum"].as_array().unwrap();

    for name in keys(&schema["properties"])
        .into_iter()
        .chain(kinds.iter().map(|k| k.as_str().unwrap().to_string()))
    {
        assert!(
            guide.contains(&format!("\n| `{name}` |")),
            "{name} has no row"
        );
    }
    for name in keys(field) {
        assert!(
            guide.contains(&format!("\n- `{name}`: ")),
            "{name} is missing"
        );
    }
    assert_eq!(schema["properties"]["formatVersion"], json!({ "const": 1 }));
}

#[test]
fn the_guide_names_the_fields_of_blocks() {
    let guide = read("docs/making-widgets.md");
    for name in [
        "perSecond",
        "scroll",
        "key",
        "play",
        "pause",
        "next",
        "previous",
        "action",
        "label",
        "disabled",
    ] {
        assert!(guide.contains(&format!("`{name}`")), "{name} is missing");
    }
}
