//! From the entries Windows keeps to the devices people know.
//!
//! One device has several entries: a headset has one for each thing it can
//! do, and often one for classic Bluetooth and one for Bluetooth LE. They
//! share a container. The level is in any of them, and stays there after the
//! device is switched off.

use std::collections::BTreeMap;

use super::{Device, Kind};

/// Longest name passed on. Someone can give a device any name.
const MAX_NAME_CHARS: usize = 200;

/// One entry, as Windows gives it. No `Debug`, like [`Device`].
#[derive(Clone, Default)]
pub struct Entry {
    /// The same for every entry of one device. Never leaves this module.
    pub container: Vec<u8>,
    /// Only of the entry that stands for the device itself: the others have
    /// the name of what they do.
    pub name: Option<String>,
    /// Such as `Input.Mouse`.
    pub category: Option<String>,
    /// Of Bluetooth LE, not of classic Bluetooth.
    pub le: bool,
    pub connected: bool,
    pub level: Option<u8>,
}

fn kind(category: &str) -> Kind {
    let category = category.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| category.contains(w));
    if has(&["headset", "headphone", "earbud"]) {
        Kind::Headset
    } else if has(&["mouse"]) {
        Kind::Mouse
    } else if has(&["keyboard"]) {
        Kind::Keyboard
    } else if has(&["gaming", "gamepad", "gamecontroller", "joystick"]) {
        Kind::Controller
    } else {
        Kind::Other
    }
}

/// The connected devices that have a level, by name. Two with the same name
/// are both there, always in the same order.
pub fn devices(entries: &[Entry]) -> Vec<Device> {
    let mut found: BTreeMap<&[u8], Vec<&Entry>> = BTreeMap::new();
    for e in entries {
        found.entry(&e.container).or_default().push(e);
    }
    let mut devices: Vec<Device> = found
        .values()
        .filter_map(|entries| {
            // With classic Bluetooth only the entry of the device itself says
            // that it is connected, and the level is in another one. A radio
            // that is not connected has an old level, also when the other
            // one is connected. Of two levels the lowest counts, so a warning
            // does not come too late.
            let on = |le| entries.iter().any(|e| e.le == le && e.connected);
            let now = entries.iter().filter(|e| on(e.le));
            let level = now.filter_map(|e| e.level).filter(|l| *l <= 100).min()?;
            let name = entries.iter().filter_map(|e| e.name.as_deref());
            let name = name.map(str::trim).find(|n| !n.is_empty());
            let kinds = entries.iter().filter_map(|e| e.category.as_deref());
            Some(Device {
                name: name
                    .unwrap_or("Bluetooth device")
                    .chars()
                    .take(MAX_NAME_CHARS)
                    .collect(),
                kind: kinds
                    .map(kind)
                    .find(|k| *k != Kind::Other)
                    .unwrap_or(Kind::Other),
                level,
            })
        })
        .collect();
    // Stable, so the container decides between two with the same name.
    devices.sort_by_cached_key(|d| d.name.to_lowercase());
    devices
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(container: u8, name: &str, connected: bool, level: Option<u8>) -> Entry {
        Entry {
            container: vec![container],
            name: (!name.is_empty()).then(|| name.into()),
            category: None,
            le: false,
            connected,
            level,
        }
    }

    fn shown(entries: &[Entry]) -> Vec<(String, u8)> {
        let list = devices(entries).into_iter();
        list.map(|d| (d.name, d.level)).collect()
    }

    #[test]
    fn nothing_paired_gives_nothing() {
        assert!(devices(&[]).is_empty());
    }

    #[test]
    fn a_device_that_is_off_is_left_out_with_its_old_level() {
        assert!(shown(&[entry(1, "Mouse", false, Some(60))]).is_empty());
        let on = shown(&[entry(1, "Mouse", true, Some(60))]);
        assert_eq!(on, [("Mouse".to_string(), 60)]);
    }

    #[test]
    fn a_device_without_a_level_is_left_out() {
        assert!(shown(&[entry(1, "Speaker", true, None)]).is_empty());
        assert!(shown(&[entry(1, "Odd", true, Some(255))]).is_empty());
        assert_eq!(shown(&[entry(1, "Flat", true, Some(0))]).len(), 1);
    }

    #[test]
    fn the_entries_of_one_device_are_one_device() {
        // The level of a classic headset is in an entry for calls.
        let entries = [
            entry(1, "Headset", true, None),
            entry(1, "", true, Some(80)),
            entry(1, "Headset", true, Some(70)),
        ];
        assert_eq!(shown(&entries), [("Headset".to_string(), 70)]);
    }

    /// Measured with classic earbuds: only the entry of the device itself
    /// says that it is connected, the one for calls has the level.
    #[test]
    fn a_level_counts_when_the_device_itself_is_connected() {
        let entries = [
            entry(1, "Headset", true, None),
            entry(1, "", false, Some(80)),
        ];
        assert_eq!(shown(&entries), [("Headset".to_string(), 80)]);
        // Not when it is another device that is connected.
        let entries = [
            entry(1, "Headset", false, None),
            entry(1, "", false, Some(80)),
            entry(2, "Speaker", true, None),
        ];
        assert!(shown(&entries).is_empty());
    }

    #[test]
    fn the_old_level_of_the_other_radio_does_not_count() {
        let le = |connected, level| Entry {
            le: true,
            ..entry(1, "Headset", connected, level)
        };
        let classic = |connected, level| {
            [
                entry(1, "Headset", connected, None),
                entry(1, "", false, level),
            ]
        };
        let [device, calls] = classic(true, Some(80));
        let both = [le(false, Some(10)), device, calls];
        assert_eq!(shown(&both), [("Headset".to_string(), 80)]);
        let [device, calls] = classic(false, Some(10));
        let both = [le(true, Some(80)), device, calls];
        assert_eq!(shown(&both), [("Headset".to_string(), 80)]);
        // Connected, but only an old level.
        let [device, calls] = classic(true, None);
        assert!(shown(&[le(false, Some(10)), device, calls]).is_empty());
    }

    #[test]
    fn two_with_the_same_name_keep_their_order() {
        let (a, b) = (
            entry(1, "Pods", true, Some(30)),
            entry(2, "Pods", true, Some(90)),
        );
        let z = entry(0, "zebra", true, Some(1));
        let want = [("Pods", 30), ("Pods", 90), ("zebra", 1)].map(|(n, l)| (n.to_string(), l));
        assert_eq!(shown(&[b.clone(), z.clone(), a.clone()]), want);
        assert_eq!(shown(&[a, b, z]), want);
    }

    #[test]
    fn names_are_never_empty_or_endless() {
        assert_eq!(
            shown(&[entry(1, "", true, Some(5))])[0].0,
            "Bluetooth device"
        );
        let long = "é".repeat(500);
        let name = &shown(&[entry(1, &long, true, Some(5))])[0].0;
        assert_eq!(name.chars().count(), MAX_NAME_CHARS);
    }

    #[test]
    fn categories_become_kinds() {
        for (category, want) in [
            // Measured on a PC with Windows 11.
            ("Communication.Headset.Bluetooth", Kind::Headset),
            ("Audio.Earbuds", Kind::Headset),
            ("Input.Mouse", Kind::Mouse),
            ("Input.Keyboard", Kind::Keyboard),
            // From the list of Microsoft.
            ("Audio.Headphone", Kind::Headset),
            ("Input.Gaming", Kind::Controller),
            ("Input.GameController", Kind::Controller),
            ("Communication.Phone.Cell", Kind::Other),
            ("", Kind::Other),
        ] {
            assert_eq!(kind(category), want, "{category}");
        }
    }

    #[test]
    fn a_known_kind_wins_from_an_unknown_one() {
        let with = |category: &str, level| Entry {
            category: Some(category.into()),
            ..entry(1, "Buds", true, level)
        };
        let list = devices(&[with("Other", None), with("Audio.Earbuds", Some(5))]);
        assert_eq!(list[0].kind, Kind::Headset);
    }
}
