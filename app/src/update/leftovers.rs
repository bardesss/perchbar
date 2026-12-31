//! What earlier updates left in the temp folder: the folder of the restart
//! helper, and the one where the updater plugin puts the installer,
//! `Perchbar-<version>-updater-<random>\Perchbar-<version>-installer.exe`.

use std::fs::{self, Metadata};
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::Path;

use semver::Version;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use crate::update::helper;

/// Something in a folder: its name, and whether it is a regular file.
type Item = (String, bool);

/// The name of the one file in `folder`, when an update made that folder.
fn file_in(folder: &str) -> Option<String> {
    if let Some(random) = folder.strip_prefix(helper::FOLDER_PREFIX) {
        return is_random(random).then(|| helper::COPY.to_string());
    }
    let rest = folder.strip_prefix("Perchbar-")?;
    let (version, random) = rest.rsplit_once("-updater-")?;
    Version::parse(version).ok()?;
    is_random(random).then(|| format!("Perchbar-{version}-installer.exe"))
}

fn is_random(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Whether `folder`, with `items` in it, holds nothing but what an update put
/// there. It is empty when the installer could not be started.
fn is_leftover(folder: &str, items: &[Item]) -> bool {
    file_in(folder).is_some_and(|only| items.iter().all(|(name, file)| *file && *name == only))
}

/// Deletes what earlier updates left in `temp`. A file in use stays until the
/// next time.
pub fn clean(temp: &Path) {
    let Ok(entries) = fs::read_dir(temp) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        // Of the entry itself, not of what a link points to.
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if file_in(&name).is_some() && meta.is_dir() && !is_link(&meta) {
            let _ = remove(&entry.path(), &name);
        }
    }
}

fn remove(folder: &Path, name: &str) -> io::Result<()> {
    let mut items = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        items.push((name, is_regular(&entry.metadata()?)));
    }
    if is_leftover(name, &items) {
        for (file, _) in &items {
            fs::remove_file(folder.join(file))?;
        }
        // Fails when something was added since.
        fs::remove_dir(folder)?;
    }
    Ok(())
}

fn is_regular(meta: &Metadata) -> bool {
    meta.is_file() && !is_link(meta)
}

fn is_link(meta: &Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::windows::process::CommandExt;
    use windows::Win32::System::Threading::CREATE_NO_WINDOW;

    #[test]
    fn helper_folders_by_name() {
        let file = file_in("perchbar-restart-aB3dE9");
        assert_eq!(file.as_deref(), Some("perchbar-restart.exe"));
        for other in [
            "perchbar",
            "perchbar-restart",
            "perchbar-restart-",
            "perchbar-restart-a b",
            "perchbar-restart-aB3dE9-mine",
            "perchbar-restart-1234.exe",
            "Perchbar-restart-aB3dE9",
            "my-perchbar-restart-aB3dE9",
            "",
        ] {
            assert_eq!(file_in(other), None, "{other}");
        }
    }

    #[test]
    fn download_folders_by_name() {
        assert_eq!(
            file_in("Perchbar-0.5.0-updater-aB3dE9").as_deref(),
            Some("Perchbar-0.5.0-installer.exe")
        );
        assert_eq!(
            file_in("Perchbar-0.5.0-rc.1-updater-aB3dE9").as_deref(),
            Some("Perchbar-0.5.0-rc.1-installer.exe")
        );
        for other in [
            "Perchbar",
            "Perchbar-0.5.0",
            "Perchbar-0.5.0-updater-",
            "Perchbar-0.5-updater-aB3dE9",
            "Perchbar--updater-aB3dE9",
            "Perchbar-notes-updater-aB3dE9",
            "Perchbar-0.5.0-updater-a b",
            "Perchbar-0.5.0-updater-aB3dE9-mine",
            "Other-0.5.0-updater-aB3dE9",
            "My Perchbar-0.5.0-updater-aB3dE9",
        ] {
            assert_eq!(file_in(other), None, "{other}");
        }
    }

    #[test]
    fn a_folder_with_anything_else_stays() {
        let folder = "Perchbar-0.5.0-updater-aB3dE9";
        let only = |items: &[(&str, bool)]| {
            let items: Vec<Item> = items.iter().map(|(n, f)| (n.to_string(), *f)).collect();
            is_leftover(folder, &items)
        };
        let installer = "Perchbar-0.5.0-installer.exe";
        assert!(only(&[(installer, true)]));
        // The plugin takes the file away itself when it cannot start it.
        assert!(only(&[]));
        assert!(!only(&[(installer, false)]), "a folder or a link");
        assert!(!only(&[(installer, true), ("notes.txt", true)]));
        assert!(!only(&[("Perchbar-0.4.0-installer.exe", true)]));
        assert!(!is_leftover("Perchbar", &[]));

        let items = [("perchbar-restart.exe".to_string(), true)];
        assert!(is_leftover("perchbar-restart-aB3dE9", &items));
        assert!(!is_leftover(folder, &items));
    }

    #[test]
    fn clean_takes_only_what_updates_left() {
        let temp = tempfile::tempdir().unwrap();
        let at = |name: &str| temp.path().join(name);
        let file = |name: &str| {
            fs::create_dir_all(at(name).parent().unwrap()).unwrap();
            fs::write(at(name), "x").unwrap();
        };
        file("perchbar-restart-aB3dE9/perchbar-restart.exe");
        file("Perchbar-0.5.0-updater-aB3dE9/Perchbar-0.5.0-installer.exe");
        fs::create_dir(at("Perchbar-0.5.0-updater-empty1")).unwrap();
        let stay = [
            "perchbar.exe",
            "Perchbar-0.6.0-updater-aB3dE9/Perchbar-0.6.0-installer.exe",
            "Perchbar-0.6.0-updater-aB3dE9/mine.txt",
            "other/Perchbar-0.5.0-installer.exe",
            "perchbar-restart-aB3dE8/perchbar-restart.exe",
            "perchbar-restart-aB3dE8/version.dll",
            "perchbar-restart-file12",
        ];
        stay.iter().for_each(|name| file(name));
        // Junctions, which need no rights, unlike symbolic links.
        file("target/Perchbar-0.7.0-installer.exe");
        file("folder/Perchbar-0.8.0-installer.exe/keep.txt");
        fs::create_dir(at("Perchbar-0.8.0-updater-aB3dE9")).unwrap();
        let junction = |link: &str, to: &str| {
            let made = std::process::Command::new("cmd.exe")
                .args(["/d", "/c", "mklink", "/J"])
                .args([at(link), at(to)])
                .creation_flags(CREATE_NO_WINDOW.0)
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
        };
        junction("Perchbar-0.7.0-updater-aB3dE9", "target");
        junction(
            r"Perchbar-0.8.0-updater-aB3dE9\Perchbar-0.8.0-installer.exe",
            r"folder\Perchbar-0.8.0-installer.exe",
        );

        clean(temp.path());

        assert!(!at("perchbar-restart-aB3dE9").exists());
        assert!(!at("Perchbar-0.5.0-updater-aB3dE9").exists());
        assert!(!at("Perchbar-0.5.0-updater-empty1").exists());
        for name in stay {
            assert!(at(name).exists(), "{name}");
        }
        assert!(at("target/Perchbar-0.7.0-installer.exe").exists());
        assert!(at("Perchbar-0.7.0-updater-aB3dE9").exists());
        assert!(at("folder/Perchbar-0.8.0-installer.exe/keep.txt").exists());
        assert!(at("Perchbar-0.8.0-updater-aB3dE9").exists());
    }

    #[test]
    fn a_file_in_use_waits_for_the_next_start() {
        use std::os::windows::fs::OpenOptionsExt;
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("Perchbar-0.5.0-updater-aB3dE9");
        fs::create_dir(&folder).unwrap();
        let installer = folder.join("Perchbar-0.5.0-installer.exe");
        fs::write(&installer, "x").unwrap();
        let busy = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&installer)
            .unwrap();
        clean(temp.path());
        assert!(installer.exists());
        drop(busy);
        clean(temp.path());
        assert!(!folder.exists());
        clean(&temp.path().join("missing"));
    }
}
