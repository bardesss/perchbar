//! What a widget with the `media` permission can ask: the list its run
//! started with, and one command per click.

use std::sync::atomic::{AtomicBool, Ordering};

use rquickjs::promise::Promised;
use rquickjs::{Ctx, Exception, Function};
use serde_json::json;

use super::MediaRun;
use crate::media::{Command, Session, Status, COMMAND_TIMEOUT};

/// Installs the hidden `__host_media_sessions() -> json` and
/// `__host_media_send(name, id) -> Promise<bool>`. `clicked`: a click started
/// this run.
pub fn install(ctx: &Ctx<'_>, media: MediaRun, clicked: bool) -> rquickjs::Result<()> {
    let MediaRun {
        sessions,
        at,
        player,
    } = media;
    let list = sessions.iter().map(|s| {
        json!({
            "id": s.id,
            "app": s.app,
            "appName": s.app_name,
            "title": s.title,
            "artist": s.artist,
            "album": s.album,
            "status": status(s),
            "position": s.position_at(at),
            "duration": s.duration,
            "canPlayPause": s.can_play_pause,
            "canNext": s.can_next,
            "canPrevious": s.can_previous,
            "cover": s.cover,
        })
    });
    let list = list.collect::<serde_json::Value>().to_string();
    let sessions = Function::new(ctx.clone(), move || list.clone())?;

    let used = AtomicBool::new(false);
    let send = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'_>, name: String, id: String| {
            let command = match name.as_str() {
                "playPause" => Command::PlayPause,
                "next" => Command::Next,
                _ => Command::Previous,
            };
            if !clicked {
                let message = format!("media.{name} only works after a click on a button");
                return Err(Exception::throw_message(&ctx, &message));
            }
            // Sent here and not when the promise is awaited: a widget may
            // return before that.
            let first = !used.swap(true, Ordering::Relaxed);
            let done = first.then(|| player.send(&id, command));
            Ok(Promised(async move {
                match done {
                    Some(done) => tokio::time::timeout(COMMAND_TIMEOUT, done)
                        .await
                        .unwrap_or(false),
                    None => false,
                }
            }))
        },
    )?;
    let globals = ctx.globals();
    globals.set("__host_media_sessions", sessions)?;
    globals.set("__host_media_send", send)
}

fn status(s: &Session) -> &'static str {
    match s.status {
        Status::Playing => "playing",
        Status::Paused => "paused",
        Status::Stopped => "stopped",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logbook::LogBook;
    use crate::manifest::{Manifest, Permissions};
    use crate::media::fake::{session, FakeMedia};
    use crate::media::{Done, Media};
    use crate::sandbox::{self, HttpClient, HttpFuture, HttpRequest, RunContext, RunError};
    use serde_json::{json, Value};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    struct NoHttp;
    impl HttpClient for NoHttp {
        fn send(&self, _req: HttpRequest) -> HttpFuture<'_> {
            Box::pin(std::future::pending())
        }
    }

    /// What `body` returns, in a run that a click on "next" started when
    /// `click`. Without `player` the widget may not see media.
    async fn run(
        body: &str,
        player: Option<Arc<dyn Media>>,
        click: bool,
    ) -> Result<Value, RunError> {
        let dir = tempfile::tempdir().unwrap();
        let script = format!(
            "export default async (input) => {{
               const {{ media }} = input;
               const result = await (async () => {{ {body} }})();
               input.storage.set('result', result);
               return {{ blocks: [] }};
             }}"
        );
        std::fs::write(dir.path().join("widget.js"), script).unwrap();
        let manifest: Manifest = serde_json::from_value(json!({
            "id": "test", "name": "Test", "formatVersion": 1
        }))
        .unwrap();
        sandbox::run(RunContext {
            manifest: Arc::new(manifest),
            widget_dir: dir.path().to_path_buf(),
            instance_id: "inst-1".into(),
            settings: Default::default(),
            http: Arc::new(NoHttp),
            storage_path: dir.path().join("inst-1.json"),
            limits: Default::default(),
            permissions: Permissions {
                media: player.is_some(),
                ..Default::default()
            },
            logbook: LogBook::default(),
            redactor: Default::default(),
            action: click.then(|| "next".into()),
            media: player.map(|player| MediaRun {
                sessions: player.sessions(),
                at: Instant::now(),
                player,
            }),
            battery: None,
            load: None,
        })
        .await?;
        let stored = std::fs::read(dir.path().join("inst-1.json")).unwrap();
        let mut stored: Value = serde_json::from_slice(&stored).unwrap();
        Ok(stored["result"].take())
    }

    fn player() -> Arc<FakeMedia> {
        let player = FakeMedia::default();
        *player.list.lock().unwrap() = vec![session("p", "Song"), session("q", "Other")];
        Arc::new(player)
    }

    fn sent(player: &FakeMedia) -> Vec<(String, Command)> {
        player.sent.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn media_exists_only_with_the_permission() {
        let body = "return 'media' in input;";
        assert_eq!(run(body, None, true).await.unwrap(), json!(false));
        assert_eq!(run(body, Some(player()), false).await.unwrap(), json!(true));
    }

    #[tokio::test]
    async fn sessions_have_the_documented_fields() {
        let player = FakeMedia::default();
        let mut full = session("p#2", "Song");
        full.app = "p".into();
        full.app_name = "Player".into();
        full.artist = "Artist".into();
        full.album = "Album".into();
        full.status = Status::Paused;
        full.position = 12.5;
        full.can_next = false;
        full.cover = Some("cover-1".into());
        let mut stopped = session("q", "");
        stopped.status = Status::Stopped;
        *player.list.lock().unwrap() = vec![full, stopped, session("r", "")];
        let body = "return media.sessions();";
        let list = run(body, Some(Arc::new(player)), false).await.unwrap();
        let want = json!({
            "id": "p#2", "app": "p", "appName": "Player",
            "title": "Song", "artist": "Artist", "album": "Album",
            "status": "paused", "position": 12.5, "duration": 200,
            "canPlayPause": true, "canNext": false, "canPrevious": true,
            "cover": "cover-1"
        });
        assert_eq!(list[0], want);
        assert_eq!(list[1]["cover"], json!(null));
        assert_eq!(list[1]["status"], json!("stopped"));
        assert_eq!(list[2]["status"], json!("playing"));
    }

    #[tokio::test]
    async fn the_position_is_that_of_the_start_of_the_run() {
        let player = FakeMedia::default();
        let mut playing = session("p", "Song");
        playing.at = Instant::now().checked_sub(Duration::from_secs(10)).unwrap();
        *player.list.lock().unwrap() = vec![playing];
        let body = "return media.sessions()[0].position;";
        let position = run(body, Some(Arc::new(player)), false).await.unwrap();
        let position = position.as_f64().unwrap();
        assert!((10.0..12.0).contains(&position), "{position}");
    }

    #[tokio::test]
    async fn the_list_stays_the_same_during_a_run() {
        let body = "
            const before = JSON.stringify(media.sessions());
            const mine = media.sessions();
            mine[0].title = 'changed';
            mine.pop();
            await media.next('p');
            return before === JSON.stringify(media.sessions());";
        assert_eq!(run(body, Some(player()), true).await.unwrap(), json!(true));
    }

    #[tokio::test]
    async fn a_control_call_needs_a_click() {
        for name in ["playPause", "next", "previous"] {
            let player = player();
            // Also without `await`, so a widget maker sees the mistake.
            let body = format!("media.{name}('p'); return 1;");
            let e = run(&body, Some(player.clone()), false).await.unwrap_err();
            let want = format!("media.{name} only works after a click on a button");
            assert_eq!(e.shown(), want);
            assert!(sent(&player).is_empty());
        }
    }

    #[tokio::test]
    async fn one_call_per_click() {
        let bodies = [
            "return [await media.next('p'), await media.next('p')];",
            "return [await media.next('p'), await media.playPause('q')];",
            "return await Promise.all([media.next('p'), media.previous('p')]);",
        ];
        for body in bodies {
            let player = player();
            let answers = run(body, Some(player.clone()), true).await.unwrap();
            assert_eq!(answers, json!([true, false]));
            assert_eq!(sent(&player), [("p".to_string(), Command::Next)]);
        }
    }

    #[tokio::test]
    async fn each_call_has_its_own_command() {
        for (name, command) in [
            ("playPause", Command::PlayPause),
            ("next", Command::Next),
            ("previous", Command::Previous),
        ] {
            let player = player();
            let body = format!("return await media.{name}('q');");
            let answer = run(&body, Some(player.clone()), true).await.unwrap();
            assert_eq!(answer, json!(true));
            assert_eq!(sent(&player), [("q".to_string(), command)]);
        }
    }

    #[tokio::test]
    async fn a_call_without_await_still_reaches_the_player() {
        let player = player();
        let body = "media.next('p'); return 1;";
        run(body, Some(player.clone()), true).await.unwrap();
        assert_eq!(sent(&player).len(), 1);
    }

    #[tokio::test]
    async fn an_unknown_player_gives_false() {
        let body = "return [await media.next('nobody'), await media.next()];";
        let answers = run(body, Some(player()), true).await.unwrap();
        assert_eq!(answers, json!([false, false]));
    }

    /// Never answers.
    #[derive(Default)]
    struct Hanging(AtomicBool);

    impl Media for Hanging {
        fn listen(&self, _on: bool) {}
        fn sessions(&self) -> Vec<Session> {
            Vec::new()
        }
        fn send(&self, _id: &str, _command: Command) -> Done {
            self.0.store(true, Ordering::Relaxed);
            Box::pin(std::future::pending())
        }
        fn shown(&self, _covers: Vec<String>) {}
    }

    #[tokio::test(start_paused = true)]
    async fn a_player_that_does_not_answer_gives_false() {
        let player = Arc::new(Hanging::default());
        let body = "return await media.next('p');";
        let answer = run(body, Some(player.clone()), true).await.unwrap();
        assert_eq!(answer, json!(false));
        assert!(player.0.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn the_hidden_functions_are_gone() {
        let body = "return Object.getOwnPropertyNames(globalThis)
            .filter((name) => name.startsWith('__host'));";
        assert_eq!(run(body, Some(player()), true).await.unwrap(), json!([]));
    }
}
