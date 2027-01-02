//! Widget manifest (`widget.json`) parsing and validation.

use std::io::Read;
use std::path::Path;

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

/// Lowest allowed refresh interval in seconds; smaller values are raised.
pub const MIN_REFRESH_SECS: u32 = 10;
/// The same for a widget that shows the load of this PC, which is old after a
/// few seconds. Not when it also contacts websites: those would be asked as
/// often.
const MIN_LOAD_REFRESH_SECS: u32 = 2;
const DEFAULT_REFRESH_SECS: u32 = 60;
const SUPPORTED_FORMAT_VERSION: u32 = 1;
/// Largest `widget.json` read.
pub const MANIFEST_MAX_BYTES: u64 = 64 * 1024;
/// Largest `widget.js` accepted when a widget is loaded.
pub const SCRIPT_MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid JSON: {0}")]
    Json(String),
    #[error("widget.js is missing")]
    MissingWidgetJs,
    #[error("{0} is larger than {1} bytes")]
    TooLarge(&'static str, u64),
    #[error("{0} must be a file in the widget folder, not a link")]
    NotAFile(&'static str),
    #[error("invalid manifest: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingKind {
    Text,
    Number,
    Select,
    Toggle,
    List,
    Secret,
    Location,
    Color,
    /// Perchbar 0.7.0 and older refuse a file with it.
    Date,
}

/// What the settings window offers to add to a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Suggest {
    /// The names of the connected Bluetooth devices that tell their level.
    BatteryDevices,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingField {
    pub key: String,
    pub label: String,
    pub kind: SettingKind,
    #[serde(default)]
    pub default: Option<serde_json::Value>,
    /// Choices for `Select` fields.
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub required: bool,
    /// For `List` fields. Perchbar 0.7.0 and older refuse a file with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggest: Option<Suggest>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "PermissionsJson")]
pub struct Permissions {
    pub network: Vec<String>,
    /// See what is playing on this PC, and control it after a click.
    pub media: bool,
    /// See the names and battery levels of connected Bluetooth devices.
    pub battery: bool,
    /// See how busy this PC is, in totals.
    pub load: bool,
}

impl Permissions {
    /// Whether the widget sees something that must not get into the log file.
    pub fn sees_private(&self) -> bool {
        self.media || self.battery || self.load
    }
}

/// `Permissions` as read from a `widget.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PermissionsJson {
    #[serde(default)]
    network: Vec<String>,
    #[serde(default)]
    media: bool,
    #[serde(default)]
    battery: bool,
    #[serde(default)]
    load: bool,
    /// Perchbar 0.4.0 and older knew `files` and `sources`, which never gave
    /// a widget anything. They are ignored, so old files still load.
    #[serde(default, rename = "files")]
    _files: IgnoredAny,
    #[serde(default, rename = "sources")]
    _sources: IgnoredAny,
}

impl From<PermissionsJson> for Permissions {
    fn from(json: PermissionsJson) -> Permissions {
        Permissions {
            network: json.network,
            media: json.media,
            battery: json.battery,
            load: json.load,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default = "default_version")]
    pub version: String,
    pub format_version: u32,
    #[serde(default = "default_refresh")]
    pub refresh: u32,
    #[serde(default)]
    pub settings: Vec<SettingField>,
    #[serde(default)]
    pub permissions: Permissions,
    /// Editor hint (`"$schema"`); ignored.
    #[serde(default, rename = "$schema", skip_serializing)]
    schema: Option<String>,
}

fn default_version() -> String {
    "0.0.0".to_string()
}

fn default_refresh() -> u32 {
    DEFAULT_REFRESH_SECS
}

/// Reads `dir/widget.json`, validates it and requires `dir/widget.js`.
/// Both must be plain files (links are refused, so nothing outside the
/// folder is read) within the size limits. Nothing is run.
pub fn load(dir: &Path) -> Result<Manifest, ManifestError> {
    let bytes = read_bounded(&dir.join("widget.json"), "widget.json", MANIFEST_MAX_BYTES)?;
    let text = String::from_utf8(bytes)
        .map_err(|_| ManifestError::Json("widget.json is not UTF-8 text".into()))?;
    // Some Windows editors save UTF-8 with a byte order mark.
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut manifest: Manifest =
        serde_json::from_str(text).map_err(|e| ManifestError::Json(e.to_string()))?;
    match plain_file(&dir.join("widget.js"), "widget.js", SCRIPT_MAX_BYTES) {
        Err(ManifestError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ManifestError::MissingWidgetJs)
        }
        other => other?,
    }
    validate(&mut manifest)?;
    Ok(manifest)
}

/// Reads `dir/widget.js` for a run, with the same checks as `load`: a
/// plain file (no link) of at most `SCRIPT_MAX_BYTES`.
pub fn read_script(dir: &Path) -> Result<String, ManifestError> {
    let bytes = read_bounded(&dir.join("widget.js"), "widget.js", SCRIPT_MAX_BYTES)?;
    String::from_utf8(bytes)
        .map_err(|_| ManifestError::Invalid("widget.js is not UTF-8 text".into()))
}

/// Reads another text file of a widget folder, with the limits of
/// [`read_script`].
pub fn read_text(dir: &Path, name: &'static str) -> Result<String, ManifestError> {
    let bytes = read_bounded(&dir.join(name), name, SCRIPT_MAX_BYTES)?;
    String::from_utf8(bytes)
        .map_err(|_| ManifestError::Invalid(format!("{name} is not UTF-8 text")))
}

/// Reads a plain file of at most `max` bytes. The read itself is bounded
/// too, so a file that grows after the check is still refused.
fn read_bounded(path: &Path, name: &'static str, max: u64) -> Result<Vec<u8>, ManifestError> {
    plain_file(path, name, max)?;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(max + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(ManifestError::TooLarge(name, max));
    }
    Ok(bytes)
}

/// Windows reparse points (symlinks, junctions and the like).
#[cfg(windows)]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Checks that `path` is a regular file (not a link or other reparse
/// point) of at most `max` bytes.
fn plain_file(path: &Path, name: &'static str, max: u64) -> Result<(), ManifestError> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_type().is_symlink() || is_reparse_point(&meta) {
        return Err(ManifestError::NotAFile(name));
    }
    if meta.len() > max {
        return Err(ManifestError::TooLarge(name, max));
    }
    Ok(())
}

fn invalid<T>(msg: impl Into<String>) -> Result<T, ManifestError> {
    Err(ManifestError::Invalid(msg.into()))
}

fn validate(m: &mut Manifest) -> Result<(), ManifestError> {
    if m.format_version != SUPPORTED_FORMAT_VERSION {
        return invalid(format!("unsupported formatVersion {}", m.format_version));
    }
    if !is_kebab_case(&m.id) {
        return invalid(format!(
            "id {:?} must be kebab-case (a-z, 0-9, hyphens)",
            m.id
        ));
    }
    if m.name.trim().is_empty() {
        return invalid("name must not be empty");
    }
    let least = if m.permissions.load && m.permissions.network.is_empty() {
        MIN_LOAD_REFRESH_SECS
    } else {
        MIN_REFRESH_SECS
    };
    m.refresh = m.refresh.max(least);
    for host in &m.permissions.network {
        if !is_bare_hostname(host) {
            return invalid(format!("network entry {host:?} must be a bare hostname"));
        }
    }
    for s in &m.settings {
        if s.key.is_empty() {
            return invalid("setting key must not be empty");
        }
        if s.kind == SettingKind::Select && s.options.is_empty() {
            return invalid(format!("select setting {:?} needs options", s.key));
        }
        // A secret is the user's own: a default would be stored as if the
        // user had saved it.
        if s.kind == SettingKind::Secret && s.default.is_some() {
            return invalid(format!("secret setting {:?} cannot have a default", s.key));
        }
        // The widget gets the default as it is, and is promised a date.
        let is_date = |v: &serde_json::Value| v.as_str().is_some_and(crate::validate::is_date);
        if s.kind == SettingKind::Date && s.default.as_ref().is_some_and(|d| !is_date(d)) {
            return invalid(format!(
                "the default of date setting {:?} must be a date like \"2027-07-15\"",
                s.key
            ));
        }
        if s.suggest.is_some() && s.kind != SettingKind::List {
            return invalid(format!(
                "setting {:?} has suggest, which only a list can have",
                s.key
            ));
        }
        // Without it there would never be anything to suggest.
        if s.suggest == Some(Suggest::BatteryDevices) && !m.permissions.battery {
            return invalid(format!(
                "setting {:?} suggests battery-devices, which needs the battery permission",
                s.key
            ));
        }
    }
    Ok(())
}

/// `^[a-z0-9]+(-[a-z0-9]+)*$`
fn is_kebab_case(id: &str) -> bool {
    !id.is_empty()
        && id.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// Dot-separated labels of ASCII letters, digits and inner hyphens: no scheme,
/// port, path, wildcard or whitespace.
fn is_bare_hostname(host: &str) -> bool {
    !host.is_empty()
        && host.split('.').all(|label| {
            let b = label.as_bytes();
            !b.is_empty()
                && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
                && b[0] != b'-'
                && b[b.len() - 1] != b'-'
        })
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn fixture(json: serde_json::Value, with_js: bool) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("widget.json"), json.to_string()).unwrap();
        if with_js {
            fs::write(dir.path().join("widget.js"), "").unwrap();
        }
        dir
    }

    fn base() -> serde_json::Value {
        json!({"id": "btc", "name": "BTC", "formatVersion": 1, "refresh": 60})
    }

    #[test]
    fn loads_valid_manifest() {
        let mut j = base();
        j["permissions"] = json!({"network": ["api.coinbase.com"]});
        let dir = fixture(j, true);
        let m = load(dir.path()).unwrap();
        assert_eq!(m.id, "btc");
        assert_eq!(m.refresh, 60);
        assert_eq!(m.permissions.network, vec!["api.coinbase.com"]);
    }

    #[test]
    fn old_files_and_sources_are_ignored() {
        let mut j = base();
        j["permissions"] = json!({
            "network": ["a.com"], "files": ["C:\\x.txt"], "sources": ["battery"]
        });
        let m = load(fixture(j, true).path()).unwrap();
        assert_eq!(m.permissions.network, ["a.com"]);
        assert_eq!(
            serde_json::to_value(&m.permissions).unwrap(),
            json!({"network": ["a.com"], "media": false, "battery": false, "load": false})
        );
        // Any other unknown field is still an error.
        let mut j = base();
        j["permissions"] = json!({"netwrok": ["a.com"]});
        assert!(matches!(
            load(fixture(j, true).path()),
            Err(ManifestError::Json(_))
        ));
    }

    #[test]
    fn leading_byte_order_mark_is_accepted() {
        let dir = fixture(base(), true);
        fs::write(
            dir.path().join("widget.json"),
            format!("\u{feff}{}", base()),
        )
        .unwrap();
        assert_eq!(load(dir.path()).unwrap().id, "btc");
    }

    #[test]
    fn refresh_below_minimum_is_raised() {
        let mut j = base();
        j["refresh"] = json!(3);
        let dir = fixture(j, true);
        assert_eq!(load(dir.path()).unwrap().refresh, 10);
    }

    #[test]
    fn missing_widget_js_is_error() {
        let dir = fixture(base(), false);
        assert!(matches!(
            load(dir.path()),
            Err(ManifestError::MissingWidgetJs)
        ));
    }

    #[test]
    fn id_must_be_kebab_case() {
        let mut j = base();
        j["id"] = json!("My Widget");
        let dir = fixture(j, true);
        assert!(matches!(load(dir.path()), Err(ManifestError::Invalid(_))));
        let mut j = base();
        j["id"] = json!("my-widget-2");
        let dir = fixture(j, true);
        assert!(load(dir.path()).is_ok());
    }

    #[test]
    fn media_is_a_permission() {
        let load_with = |permissions: serde_json::Value| {
            let mut j = base();
            j["permissions"] = permissions;
            load(fixture(j, true).path())
        };
        assert!(load_with(json!({"media": true})).unwrap().permissions.media);
        assert!(!load_with(json!({})).unwrap().permissions.media);
        assert!(matches!(
            load_with(json!({"media": "yes"})),
            Err(ManifestError::Json(_))
        ));
    }

    #[test]
    fn battery_is_a_permission() {
        let load_with = |permissions: serde_json::Value| {
            let mut j = base();
            j["permissions"] = permissions;
            load(fixture(j, true).path())
        };
        let battery = |p| load_with(p).unwrap().permissions.battery;
        assert!(battery(json!({"battery": true})));
        assert!(!battery(json!({"media": true})));
        assert!(load_with(json!({"battery": "yes"})).is_err());
    }

    #[test]
    fn what_windows_tells_a_widget_is_private() {
        let private = |permissions: serde_json::Value| {
            serde_json::from_value::<Permissions>(permissions)
                .unwrap()
                .sees_private()
        };
        for name in ["media", "battery", "load"] {
            assert!(private(json!({name: true})), "{name}");
        }
        assert!(!private(json!({"network": ["a.com"]})));
    }

    #[test]
    fn load_is_a_permission() {
        let load_with = |permissions: serde_json::Value| {
            let mut j = base();
            j["permissions"] = permissions;
            load(fixture(j, true).path())
        };
        let asks = |p| load_with(p).unwrap().permissions.load;
        assert!(asks(json!({"load": true})));
        assert!(!asks(json!({"battery": true})));
        assert!(load_with(json!({"load": "yes"})).is_err());
    }

    #[test]
    fn only_a_widget_with_load_and_no_websites_may_run_every_two_seconds() {
        let refresh = |secs: u32, permissions: serde_json::Value| {
            let mut j = base();
            j["refresh"] = json!(secs);
            j["permissions"] = permissions;
            load(fixture(j, true).path()).unwrap().refresh
        };
        assert_eq!(refresh(2, json!({"load": true})), 2);
        assert_eq!(refresh(5, json!({"load": true})), 5);
        assert_eq!(refresh(0, json!({"load": true})), 2);
        assert_eq!(refresh(2, json!({"load": true, "network": ["a.com"]})), 10);
        assert_eq!(refresh(2, json!({"media": true, "battery": true})), 10);
        assert_eq!(refresh(2, json!({"load": false})), 10);
    }

    #[test]
    fn oversized_files_are_refused() {
        let dir = fixture(base(), true);
        let mut big = base();
        big["description"] = json!("x".repeat(MANIFEST_MAX_BYTES as usize));
        fs::write(dir.path().join("widget.json"), big.to_string()).unwrap();
        assert!(matches!(
            load(dir.path()),
            Err(ManifestError::TooLarge("widget.json", _))
        ));

        let dir = fixture(base(), true);
        let js = vec![b' '; SCRIPT_MAX_BYTES as usize + 1];
        fs::write(dir.path().join("widget.js"), js).unwrap();
        assert!(matches!(
            load(dir.path()),
            Err(ManifestError::TooLarge("widget.js", _))
        ));
    }

    #[test]
    fn widget_js_folder_is_not_a_file() {
        let dir = fixture(base(), false);
        fs::create_dir(dir.path().join("widget.js")).unwrap();
        assert!(matches!(
            load(dir.path()),
            Err(ManifestError::NotAFile("widget.js"))
        ));
    }

    #[test]
    fn unknown_format_version_is_error() {
        let mut j = base();
        j["formatVersion"] = json!(2);
        let dir = fixture(j, true);
        assert!(matches!(load(dir.path()), Err(ManifestError::Invalid(_))));
    }

    #[test]
    fn network_entries_must_be_bare_hostnames() {
        for bad in ["https://x.com/path", "x.com:8080"] {
            let mut j = base();
            j["permissions"] = json!({"network": [bad]});
            let dir = fixture(j, true);
            assert!(
                matches!(load(dir.path()), Err(ManifestError::Invalid(_))),
                "{bad}"
            );
        }
        let mut j = base();
        j["permissions"] = json!({"network": ["api.x.com"]});
        let dir = fixture(j, true);
        assert!(load(dir.path()).is_ok());
    }

    #[test]
    fn select_requires_options() {
        let mut j = base();
        j["settings"] = json!([{"key": "unit", "label": "Unit", "kind": "select", "options": []}]);
        let dir = fixture(j, true);
        assert!(matches!(load(dir.path()), Err(ManifestError::Invalid(_))));
    }

    #[test]
    fn secret_setting_has_no_default() {
        let mut j = base();
        j["settings"] = json!([
            {"key": "apiKey", "label": "API key", "kind": "secret", "default": "sk-author"}
        ]);
        let dir = fixture(j, true);
        assert!(matches!(load(dir.path()), Err(ManifestError::Invalid(_))));
        let mut j = base();
        j["settings"] = json!([{"key": "apiKey", "label": "API key", "kind": "secret"}]);
        let dir = fixture(j, true);
        assert!(load(dir.path()).is_ok());
    }

    /// The error of a manifest with `setting` and `permissions`, if any.
    #[test]
    fn the_default_of_a_date_must_be_a_date() {
        let with = |default: serde_json::Value| {
            let mut m = base();
            m["settings"] = json!([
                {"key": "day", "label": "Day", "kind": "date", "default": default}
            ]);
            load(fixture(m, true).path())
        };
        for good in [json!("2027-07-15"), json!(null)] {
            assert!(with(good.clone()).is_ok(), "{good}");
        }
        for bad in [json!("2027-02-30"), json!("tomorrow"), json!(""), json!(5)] {
            let e = with(bad.clone()).unwrap_err().to_string();
            assert!(
                e.contains("\"day\"") && e.contains("2027-07-15"),
                "{bad}: {e}"
            );
        }
    }

    fn suggest_error(setting: serde_json::Value, permissions: serde_json::Value) -> Option<String> {
        let mut j = base();
        j["settings"] = json!([setting]);
        j["permissions"] = permissions;
        load(fixture(j, true).path()).err().map(|e| e.to_string())
    }

    #[test]
    fn a_list_can_suggest_devices() {
        let list = json!({
            "key": "devices", "label": "Devices", "kind": "list", "suggest": "battery-devices"
        });
        assert_eq!(suggest_error(list, json!({"battery": true})), None);
    }

    #[test]
    fn only_a_list_can_suggest() {
        for kind in [
            "text", "number", "select", "toggle", "secret", "location", "color",
        ] {
            let setting = json!({
                "key": "device", "label": "Device", "kind": kind, "options": ["a"],
                "suggest": "battery-devices"
            });
            assert_eq!(
                suggest_error(setting, json!({"battery": true})).unwrap(),
                "invalid manifest: setting \"device\" has suggest, which only a list can have",
                "{kind}"
            );
        }
    }

    #[test]
    fn suggesting_devices_needs_the_battery_permission() {
        let list = json!({
            "key": "devices", "label": "Devices", "kind": "list", "suggest": "battery-devices"
        });
        assert_eq!(
            suggest_error(list, json!({"media": true})).unwrap(),
            "invalid manifest: setting \"devices\" suggests battery-devices, which needs the battery permission"
        );
    }

    #[test]
    fn an_unknown_suggest_names_the_one_there_is() {
        let list = json!({
            "key": "devices", "label": "Devices", "kind": "list", "suggest": "printers"
        });
        let e = suggest_error(list, json!({"battery": true})).unwrap();
        assert!(
            e.contains("printers") && e.contains("battery-devices"),
            "{e}"
        );
    }
}
