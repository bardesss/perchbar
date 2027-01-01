//! Keeps `docs/making-widgets.md` in step with the code: its example runs in
//! the real sandbox, and every manifest field and setting kind is in it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{json, Map, Value};

use perchbar::battery::{Device, Kind};
use perchbar::display::{self, Block, Output};
use perchbar::load::{Memory, NoLoad, Reading};
use perchbar::logbook::LogBook;
use perchbar::manifest;
use perchbar::media::{Command, Done, Media, Session, Status};
use perchbar::sandbox::{
    self, HttpClient, HttpFuture, HttpRequest, HttpResponse, Limits, LoadRun, MediaRun, RunContext,
    RunError,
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
    run_with(dir, http, data, action, None).await
}

async fn run_with(
    dir: &Path,
    http: Arc<FakeHttp>,
    data: &Path,
    action: Option<&str>,
    media: Option<MediaRun>,
) -> Result<Output, RunError> {
    sandbox::run(context(dir, http, data, action, media)).await
}

fn context(
    dir: &Path,
    http: Arc<FakeHttp>,
    data: &Path,
    action: Option<&str>,
    media: Option<MediaRun>,
) -> RunContext {
    let m = manifest::load(dir).unwrap();
    let settings: Map<String, Value> = m
        .settings
        .iter()
        .filter_map(|f| f.default.clone().map(|d| (f.key.clone(), d)))
        .collect();
    RunContext {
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
        media,
        battery: None,
        load: None,
    }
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
        .filter(|v| {
            ["blocks", "frames", "hide"]
                .iter()
                .any(|k| v.get(k).is_some())
        })
        .collect();
    assert_eq!(returned.len(), 4);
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

#[test]
fn the_guide_names_everything_media_has() {
    let guide = read("docs/making-widgets.md");
    for field in [
        "id",
        "app",
        "appName",
        "title",
        "artist",
        "album",
        "status",
        "position",
        "duration",
        "canPlayPause",
        "canNext",
        "canPrevious",
        "cover",
    ] {
        // In the table of the fields, some of them together in one row.
        let row = guide
            .lines()
            .any(|l| l.starts_with("| `") && l.contains(&format!("`{field}`")));
        assert!(row, "{field} has no row");
    }
    for name in [
        "media.sessions()",
        "media.playPause(id)",
        "media.next(id)",
        "media.previous(id)",
        "image",
    ] {
        assert!(guide.contains(&format!("`{name}`")), "{name} is missing");
    }
    assert!(guide.contains("\"media\": true"));
}

/// Two players that take every command.
#[derive(Default)]
struct FakePlayers(Mutex<Vec<(String, Command)>>);

impl Media for FakePlayers {
    fn listen(&self, _on: bool) {}
    fn sessions(&self) -> Vec<Session> {
        let player = |id: &str, title: &str, cover: Option<&str>| Session {
            id: id.into(),
            app: id.into(),
            app_name: "Player".into(),
            title: title.into(),
            artist: "Artist".into(),
            album: String::new(),
            status: Status::Playing,
            position: 60.0,
            at: Instant::now(),
            duration: 240.0,
            can_play_pause: true,
            can_next: true,
            can_previous: false,
            cover: cover.map(String::from),
        };
        vec![
            player("one", "First song", Some("cover-1")),
            player("two", "Second song", None),
        ]
    }
    fn send(&self, id: &str, command: Command) -> Done {
        self.0.lock().unwrap().push((id.into(), command));
        Box::pin(async { true })
    }
    fn shown(&self, _covers: Vec<String>) {}
}

#[tokio::test]
async fn the_media_example_runs() {
    let manifest = code_blocks("json")
        .into_iter()
        .find(|c| c.contains("\"media\": true") && c.contains("\"id\""))
        .expect("a widget.json with media");
    let code = code_blocks("js")
        .into_iter()
        .find(|c| c.contains("media.sessions()"))
        .expect("an example with media");
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("widget.json"), manifest).unwrap();
    std::fs::write(dir.path().join("widget.js"), code).unwrap();
    let players = Arc::new(FakePlayers::default());
    let data = tempfile::tempdir().unwrap();
    let show = async |sessions: Vec<Session>, action: Option<&str>| {
        let media = MediaRun {
            sessions,
            at: Instant::now(),
            player: players.clone(),
        };
        let http = FakeHttp::new(200, "");
        run_with(dir.path(), http, data.path(), action, Some(media)).await
    };

    let out = show(players.sessions(), None).await.unwrap();
    assert_eq!(out.key.as_deref(), Some("First song"));
    assert!(matches!(&out.frames[0].blocks[1], Block::Stack { top, .. }
        if matches!(&**top, Block::Text { value, .. } if value == "First song")));
    assert_eq!(out.covers(), ["cover-1"]);
    assert!(out.has_moving_bar());
    assert!(players.0.lock().unwrap().is_empty());

    show(players.sessions(), Some("next")).await.unwrap();
    let sent = std::mem::take(&mut *players.0.lock().unwrap());
    assert_eq!(sent, [("one".to_string(), Command::Next)]);

    for action in [None, Some("next")] {
        let out = show(Vec::new(), action).await.unwrap();
        assert_eq!(texts(&out), ["Nothing playing"]);
    }
    assert!(players.0.lock().unwrap().is_empty());
}

#[test]
fn the_guide_names_everything_battery_has() {
    let guide = read("docs/making-widgets.md");
    for text in [
        "\"battery\": true",
        "`battery.devices()`",
        "| `name` |",
        "| `kind` |",
        "| `level` |",
        "`\"headset\"`",
        "`\"mouse\"`",
        "`\"keyboard\"`",
        "`\"controller\"`",
        "`\"other\"`",
        "`headset`, `mouse`, `keyboard` and `controller`",
    ] {
        assert!(guide.contains(text), "{text} is missing");
    }
    let asks =
        "This widget can see the names and battery levels of your connected Bluetooth devices.";
    assert!(guide.contains(asks));
    assert!(read("ui/src/lib/permissions.ts").contains(asks));
}

#[tokio::test]
async fn the_battery_example_runs() {
    let manifest = code_blocks("json")
        .into_iter()
        .find(|c| c.contains("\"battery\": true") && c.contains("\"id\""))
        .expect("a widget.json with battery");
    let code = code_blocks("js")
        .into_iter()
        .find(|c| c.contains("battery.devices()"))
        .expect("an example with battery");
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("widget.json"), manifest).unwrap();
    std::fs::write(dir.path().join("widget.js"), code).unwrap();
    let data = tempfile::tempdir().unwrap();
    let show = async |devices: Vec<Device>| {
        let ctx = context(dir.path(), FakeHttp::new(200, ""), data.path(), None, None);
        let battery = Some(devices);
        sandbox::run(RunContext { battery, ..ctx }).await.unwrap()
    };
    let device = |name: &str, kind, level| Device {
        name: name.into(),
        kind,
        level,
    };

    assert!(show(Vec::new()).await.hide.is_some());
    let list = vec![
        device("Buds", Kind::Headset, 80),
        device("Mouse", Kind::Mouse, 15),
    ];
    let out = show(list).await;
    assert!(matches!(&out.frames[0].blocks[1], Block::Text { value, .. } if value == "15%"));
    assert_eq!(
        out.frames[0].tooltip.as_deref(),
        Some("Buds: 80%\nMouse: 15%")
    );
}

#[test]
fn the_guide_names_everything_load_has() {
    let guide = read("docs/making-widgets.md");
    for text in [
        "\"load\": true",
        "`load.now()`",
        "| `cpu` |",
        "| `memory` | `{ used, total }`",
        "| `network` | `{ down, up }`",
        "| `disk` |",
        "| `past` | `{ cpu, memory, disk }`",
        "`load.graphics()`",
        "`{ busy, past }`",
        "`load.graphicsTemperature()`",
        "can go down to 2",
    ] {
        assert!(guide.contains(text), "{text} is missing");
    }
    let asks = "This widget can see how busy this PC is: processor, memory, graphics, disk \
                and network speed, and the temperature of the graphics. It cannot see which programs or websites.";
    assert!(guide.contains(asks));
    assert!(read("ui/src/lib/permissions.ts").contains(asks));
}

#[tokio::test]
async fn the_load_example_runs() {
    let manifest = code_blocks("json")
        .into_iter()
        .find(|c| c.contains("\"load\": true") && c.contains("\"id\""))
        .expect("a widget.json with load");
    let code = code_blocks("js")
        .into_iter()
        .find(|c| c.contains("load.now()"))
        .expect("an example with load");
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("widget.json"), manifest).unwrap();
    std::fs::write(dir.path().join("widget.js"), code).unwrap();
    assert_eq!(manifest::load(dir.path()).unwrap().refresh, 2);
    let data = tempfile::tempdir().unwrap();
    let show = async |reading: Reading| {
        let ctx = context(dir.path(), FakeHttp::new(200, ""), data.path(), None, None);
        let load = Some(LoadRun {
            reading,
            source: Arc::new(NoLoad),
        });
        sandbox::run(RunContext { load, ..ctx }).await.unwrap()
    };

    assert_eq!(texts(&show(Reading::default()).await), ["–"]);
    let out = show(Reading {
        cpu: Some(0.24),
        memory: Some(Memory { used: 1, total: 4 }),
        ..Default::default()
    })
    .await;
    assert_eq!(texts(&out), ["24%"]);
    assert_eq!(out.frames[0].tooltip.as_deref(), Some("Memory: 25% in use"));
}
