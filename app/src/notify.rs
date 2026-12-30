//! Windows notifications about updates.

use std::fmt::Display;
use std::sync::{Mutex, MutexGuard};

use windows::core::{h, IInspectable, HSTRING};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::UI::Notifications::{
    ToastFailedEventArgs, ToastNotification, ToastNotificationManager,
};

use crate::settings_window::{FOCUS_UPDATE, FOCUS_WHATS_NEW};
use crate::update::{short_version, Notice};

/// Windows takes the name and the icon from the Start menu shortcut with this
/// identity, which the installer makes.
const APP_ID: &HSTRING = h!("dev.perchbar.app");

/// The title and the line under it, which can be empty.
pub fn text(notice: &Notice) -> (String, String) {
    let (title, body) = match notice {
        Notice::Available(v) => (
            format!("Perchbar {} is available", short_version(v)),
            "Click to see and install it.",
        ),
        Notice::Updated(v) => (format!("Perchbar was updated to {}", short_version(v)), ""),
        Notice::GaveUp(v) => (
            format!(
                "Perchbar {} could not be installed automatically",
                short_version(v)
            ),
            "Click to install it yourself.",
        ),
    };
    (title, body.to_string())
}

/// What a click shows in the settings window.
pub fn focus(notice: &Notice) -> &'static str {
    match notice {
        Notice::Available(_) | Notice::GaveUp(_) => FOCUS_UPDATE,
        Notice::Updated(_) => FOCUS_WHATS_NEW,
    }
}

/// The last notification. Without it Windows has nobody to tell about a click.
static LAST: Mutex<Option<ToastNotification>> = Mutex::new(None);

/// Shows `notice` and returns at once. `on_click` runs on a thread of Windows
/// and must not block or panic. A failure is only logged.
pub fn show(notice: &Notice, on_click: impl Fn() + Send + 'static) {
    let (title, body) = text(notice);
    // Windows can take its time, and the caller holds the update service.
    let thread = std::thread::Builder::new().name("notification".into());
    let started = thread.spawn(move || {
        if let Err(e) = show_and_keep(&title, &body, on_click) {
            warn(e.code().0, e);
        }
    });
    if let Err(e) = started {
        warn(e.raw_os_error().unwrap_or(0), e);
    }
}

fn show_and_keep(
    title: &str,
    body: &str,
    on_click: impl Fn() + Send + 'static,
) -> windows::core::Result<()> {
    // Keeps COM's multithreaded apartment alive for as long as Perchbar runs:
    // the notification lives in it, and this thread ends.
    // SAFETY: takes nothing; the cookie is only needed to undo it.
    let _ = unsafe { CoIncrementMTAUsage() }?;

    let toast = toast(title, body)?;
    toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
        move |_, _| {
            on_click();
            Ok(())
        },
    ))?;
    toast.Failed(
        &TypedEventHandler::<ToastNotification, ToastFailedEventArgs>::new(|_, args| {
            let code = args.ok()?.ErrorCode()?;
            warn(code.0, windows::core::Error::from(code));
            Ok(())
        }),
    )?;
    ToastNotificationManager::CreateToastNotifierWithId(APP_ID)?.Show(&toast)?;
    // Dropped here, after the lock.
    let _previous = lock(&LAST).replace(toast);
    Ok(())
}

/// The notification, not shown yet. All have the same tag and group, so a new
/// one replaces the older one in the notification centre.
fn toast(title: &str, body: &str) -> windows::core::Result<ToastNotification> {
    let toast = ToastNotification::CreateToastNotification(&markup(title, body)?)?;
    toast.SetTag(h!("update"))?;
    toast.SetGroup(h!("perchbar"))?;
    Ok(toast)
}

/// What Windows shows. The lines go in as text nodes, so nothing in them can
/// be taken for markup.
fn markup(title: &str, body: &str) -> windows::core::Result<XmlDocument> {
    let xml = XmlDocument::new()?;
    xml.LoadXml(h!(
        r#"<toast><visual><binding template="ToastGeneric"/></visual></toast>"#
    ))?;
    let binding = xml.SelectSingleNode(h!("//binding"))?;
    for line in [title, body].into_iter().filter(|line| !line.is_empty()) {
        let text = xml.CreateElement(h!("text"))?;
        text.SetInnerText(&HSTRING::from(line))?;
        binding.AppendChild(&text)?;
    }
    Ok(xml)
}

/// The error codes that are in the log already.
struct Seen(Mutex<Vec<i32>>);

impl Seen {
    const fn new() -> Seen {
        Seen(Mutex::new(Vec::new()))
    }

    fn is_new(&self, code: i32) -> bool {
        let mut codes = lock(&self.0);
        let new = !codes.contains(&code);
        if new {
            codes.push(code);
        }
        new
    }
}

/// Logs each kind of error once per run.
fn warn(code: i32, error: impl Display) {
    static SEEN: Seen = Seen::new();
    if SEEN.is_new(code) {
        log::warn!("cannot show a notification: {error}");
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lines of the notification, as Windows reads them.
    fn lines(title: &str, body: &str) -> Vec<String> {
        let xml = markup(title, body).unwrap().GetXml().unwrap().to_string();
        let doc = roxmltree::Document::parse(&xml).unwrap();
        doc.descendants()
            .filter(|n| n.has_tag_name("text"))
            .map(|n| {
                let parent = n.parent().unwrap();
                assert_eq!(parent.attribute("template"), Some("ToastGeneric"));
                n.text().unwrap_or_default().to_string()
            })
            .collect()
    }

    #[test]
    fn each_notice_has_its_text() {
        let version = || "0.5.0".to_string();
        for (notice, title, body) in [
            (
                Notice::Available(version()),
                "Perchbar 0.5.0 is available",
                "Click to see and install it.",
            ),
            (
                Notice::Updated(version()),
                "Perchbar was updated to 0.5.0",
                "",
            ),
            (
                Notice::GaveUp(version()),
                "Perchbar 0.5.0 could not be installed automatically",
                "Click to install it yourself.",
            ),
        ] {
            assert_eq!(text(&notice), (title.to_string(), body.to_string()));
        }
    }

    #[test]
    fn a_click_shows_the_update_or_what_it_brought() {
        for (notice, shown) in [
            (Notice::Available as fn(String) -> Notice, "@update"),
            (Notice::Updated, "@whats-new"),
            (Notice::GaveUp, "@update"),
        ] {
            assert_eq!(focus(&notice("0.5.0".into())), shown);
        }
    }

    #[test]
    fn a_long_version_is_cut() {
        let long = format!("0.5.0-{}", "x".repeat(500));
        let cut = format!("0.5.0-{}…", "x".repeat(25));
        for notice in [Notice::Available, Notice::Updated, Notice::GaveUp] {
            let (title, _) = text(&notice(long.clone()));
            assert!(title.contains(&cut), "{title}");
        }
    }

    #[test]
    fn markup_is_escaped() {
        let title = r#"Perchbar <b>1</b> & "2" ]]> &amp; is available"#;
        assert_eq!(lines(title, "<text>&"), [title, "<text>&"]);
    }

    #[test]
    fn an_empty_second_line_is_left_out() {
        assert_eq!(lines("a", ""), ["a"]);
    }

    #[test]
    fn a_new_notification_replaces_the_older_one() {
        for title in ["a", "b"] {
            let toast = toast(title, "").unwrap();
            assert_eq!(toast.Tag().unwrap(), "update");
            assert_eq!(toast.Group().unwrap(), "perchbar");
        }
    }

    #[test]
    fn an_error_is_new_once() {
        let seen = Seen::new();
        assert!(seen.is_new(5));
        assert!(!seen.is_new(5));
        assert!(seen.is_new(6));
        assert!(!seen.is_new(5));
    }
}
