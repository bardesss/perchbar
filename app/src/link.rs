//! The links that a click on a notification opens. Windows starts Perchbar with
//! the link as its first argument, also when Perchbar is not running. The
//! installer registers the scheme (`plugins.deep-link` in `tauri.conf.json`)
//! and the uninstaller removes it.
//!
//! Any program or web page can open such a link. So a link only names one of a
//! few views, and nothing else in it is used.

use std::ffi::OsStr;

/// Something in the settings window that a link can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Update,
    WhatsNew,
}

impl View {
    const ALL: [View; 2] = [View::Update, View::WhatsNew];

    pub fn url(self) -> &'static str {
        match self {
            View::Update => "perchbar://update",
            View::WhatsNew => "perchbar://whats-new",
        }
    }

    /// What the settings window calls it.
    pub fn focus(self) -> &'static str {
        match self {
            View::Update => crate::settings_window::FOCUS_UPDATE,
            View::WhatsNew => crate::settings_window::FOCUS_WHATS_NEW,
        }
    }

    /// The view that `arg` links to. None for anything but the exact links.
    /// Windows adds a slash to the link of a notification.
    pub fn from_arg(arg: &OsStr) -> Option<View> {
        let link = arg.to_str()?;
        let link = link.strip_suffix('/').unwrap_or(link);
        Self::ALL
            .into_iter()
            .find(|view| link.eq_ignore_ascii_case(view.url()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(arg: &str) -> Option<View> {
        View::from_arg(OsStr::new(arg))
    }

    #[test]
    fn each_view_has_its_link() {
        for v in View::ALL {
            assert_eq!(view(v.url()), Some(v));
            assert_eq!(view(&format!("{}/", v.url())), Some(v));
        }
        assert_eq!(view("PERCHBAR://Update"), Some(View::Update));
    }

    #[test]
    fn anything_else_is_no_link() {
        for arg in [
            "",
            "/",
            "update",
            "@update",
            "perchbar:",
            "perchbar://",
            "perchbar:update",
            "perchbar://update//",
            "perchbar://update/now",
            "perchbar://update?install=1",
            "perchbar://update#x",
            "perchbar://update ",
            "perchbar://some-widget",
            "https://update",
            crate::update::helper::FLAG,
        ] {
            assert_eq!(view(arg), None, "{arg:?}");
        }
    }

    #[test]
    fn the_installer_registers_the_scheme() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let schemes = &conf["plugins"]["deep-link"]["desktop"]["schemes"];
        assert_eq!(schemes, &serde_json::json!(["perchbar"]));
        for v in View::ALL {
            assert!(v.url().starts_with("perchbar://"));
        }
    }
}
