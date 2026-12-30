//! What the updater remembers between runs (`update.json`).

use std::io;
use std::path::Path;

use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateState {
    /// The last check that succeeded.
    pub last_check: Option<i64>,
    /// Cleared by a successful check.
    pub last_failed_check: Option<i64>,
    /// In a row.
    pub failed_checks: u32,
    pub found: Option<String>,
    /// What changed in `found`, as in `CHANGELOG.md`.
    #[serde(deserialize_with = "lenient")]
    pub found_notes: Option<String>,
    pub announced: Option<String>,
    pub tries_version: Option<String>,
    /// When `tries_version` was tried automatically.
    pub tries: Vec<i64>,
    pub installing: Option<Installing>,
    pub download_failed_at: Option<i64>,
    #[serde(deserialize_with = "lenient")]
    pub failed_downloads: Option<FailedDownloads>,
    pub last_error: Option<String>,
}

/// How often `version` could not be downloaded automatically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedDownloads {
    pub version: String,
    pub count: u32,
}

/// An install that was started and not yet seen to have worked or failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Installing {
    pub version: String,
    pub by_hand: bool,
}

/// A bad value counts as none, so it does not reset the rest: that holds the
/// tries, which keep Perchbar from installing again and again.
fn lenient<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).ok())
}

/// Reads `update.json`. A missing or damaged file is an empty state. One that
/// cannot be read now, such as when it is in use, is an error: it can hold
/// tries, so do not save over it.
pub fn load(path: &Path) -> io::Result<UpdateState> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(UpdateState::default()),
        Err(e) => return Err(e),
    };
    let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    Ok(serde_json::from_slice(json).unwrap_or_default())
}

/// Writes `<path>.tmp` next to the target, then renames it over the target.
pub fn save(path: &Path, s: &UpdateState) -> io::Result<()> {
    let json = serde_json::to_string_pretty(s).map_err(io::Error::other)?;
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

/// Saves why the install that `update.json` tells about went wrong, for a
/// process that ends right after.
pub fn save_error(path: &Path, message: &str) -> io::Result<()> {
    let mut s = load(path)?;
    s.last_error = Some(message.to_string());
    save(path, &s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_damaged_file_is_empty_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update.json");
        assert_eq!(load(&path).unwrap(), UpdateState::default());
        for bad in ["{", r#"{"tries":"x"}"#] {
            std::fs::write(&path, bad).unwrap();
            assert_eq!(load(&path).unwrap(), UpdateState::default(), "{bad}");
        }
    }

    #[test]
    fn damaged_notes_do_not_reset_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update.json");
        // Without `tries`, Perchbar could install again and again.
        for json in [r#"{"tries":[1],"foundNotes":5}"#, r#"{"tries":[1]}"#] {
            std::fs::write(&path, json).unwrap();
            let got = load(&path).unwrap();
            assert_eq!((got.tries, got.found_notes), (vec![1], None), "{json}");
        }
    }

    #[test]
    fn a_damaged_count_of_failed_downloads_does_not_reset_the_tries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update.json");
        for bad in ["5", "null", "{}", r#"{"version":"0.5.0","count":-1}"#] {
            let json = format!(r#"{{"tries":[1],"failedDownloads":{bad}}}"#);
            std::fs::write(&path, json).unwrap();
            let got = load(&path).unwrap();
            assert_eq!((got.tries, got.failed_downloads), (vec![1], None), "{bad}");
        }
    }

    #[test]
    fn a_file_in_use_is_not_an_empty_state() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update.json");
        std::fs::write(&path, r#"{"tries":[1]}"#).unwrap();
        let mut open = std::fs::File::options();
        let busy = open.read(true).share_mode(0).open(&path).unwrap();
        assert!(load(&path).is_err());
        assert!(save_error(&path, "no").is_err());
        assert!(!dir.path().join("update.json.tmp").exists());
        drop(busy);
        assert_eq!(load(&path).unwrap().tries, [1]);
        save_error(&path, "no").unwrap();
        assert_eq!(load(&path).unwrap().tries, [1]);
    }

    #[test]
    fn saving_an_error_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update.json");
        let before = UpdateState {
            found: Some("0.5.0".into()),
            found_notes: Some("## [0.5.0]".into()),
            tries_version: Some("0.5.0".into()),
            tries: vec![4],
            installing: Some(Installing {
                version: "0.5.0".into(),
                by_hand: true,
            }),
            ..UpdateState::default()
        };
        save(&path, &before).unwrap();
        save_error(&path, "no").unwrap();
        let expected = UpdateState {
            last_error: Some("no".into()),
            ..before
        };
        assert_eq!(load(&path).unwrap(), expected);
    }

    #[test]
    fn state_survives_a_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update.json");
        let state = UpdateState {
            last_check: Some(1),
            last_failed_check: Some(2),
            failed_checks: 3,
            found: Some("0.5.0".into()),
            found_notes: Some("## [0.5.0]".into()),
            announced: Some("0.5.0".into()),
            tries_version: Some("0.5.0".into()),
            tries: vec![4, 5],
            installing: Some(Installing {
                version: "0.5.0".into(),
                by_hand: true,
            }),
            download_failed_at: Some(6),
            failed_downloads: Some(FailedDownloads {
                version: "0.5.0".into(),
                count: 2,
            }),
            last_error: Some("no".into()),
        };
        save(&path, &state).unwrap();
        assert_eq!(load(&path).unwrap(), state);
        let json = std::fs::read_to_string(&path).unwrap();
        assert!(json.contains("\"lastFailedCheck\""), "{json}");
        assert!(json.contains("\"byHand\""), "{json}");
    }
}
