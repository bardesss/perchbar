//! The files of the widgets that come with Perchbar, in every version so far.
//! With these Perchbar knows a widget that nobody changed, and may replace it.
//!
//! Changed a file in `widgets/`? The tests then fail and print the new record.
//! Add it, and leave the others as they are: without the record of a released
//! version, the people who have that one keep their old widget for good. One
//! that was never released does no harm.

use crate::manifest::Permissions;

/// A widget as it was from version `since` on, which is only for people to
/// read.
pub struct Shipped {
    pub since: &'static str,
    /// The permissions in widget.json.
    pub network: &'static [&'static str],
    pub media: bool,
    pub battery: bool,
    pub load: bool,
    /// The [`checksum`] of each file.
    pub json: &'static str,
    pub script: &'static str,
    pub readme: &'static str,
}

impl Shipped {
    pub fn file(&self, name: &str) -> Option<&'static str> {
        match name {
            "widget.json" => Some(self.json),
            "widget.js" => Some(self.script),
            "README.md" => Some(self.readme),
            _ => None,
        }
    }

    pub fn permissions(&self) -> Permissions {
        Permissions {
            network: self.network.iter().map(|h| h.to_string()).collect(),
            media: self.media,
            battery: self.battery,
            load: self.load,
        }
    }
}

/// The SHA-256 of a text, with every line ending as `\n`: which one a file
/// has depends on the PC that Perchbar was built on.
pub fn checksum(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let digest = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
    digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

pub const BITCOIN_PRICE: &[Shipped] = &[
    Shipped {
        since: "0.2.0",
        network: &["api.coinbase.com"],
        media: false,
        battery: false,
        load: false,
        json: "27984ef279313529432933074619e433aafee2b8cf4d808398de542e2602ceb9",
        script: "36c11d3c587bc3b55e07e3601bce392f3da3fb4a228f7055837c1bcaf289af9e",
        readme: "70c77ebd9ba43bb24ee9f93fc1e684b37a8b749cc25d3c835cc5dd21bbf55f5c",
    },
    Shipped {
        since: "0.5.0",
        network: &["api.coinbase.com"],
        media: false,
        battery: false,
        load: false,
        json: "40383e86f5bbbaccbeebadda0b963d0bf7f8e8452506f8c75d4c552e3c3e3473",
        script: "36c11d3c587bc3b55e07e3601bce392f3da3fb4a228f7055837c1bcaf289af9e",
        readme: "70c77ebd9ba43bb24ee9f93fc1e684b37a8b749cc25d3c835cc5dd21bbf55f5c",
    },
];

pub const WORLD_CLOCK: &[Shipped] = &[
    Shipped {
        since: "0.2.0",
        network: &[],
        media: false,
        battery: false,
        load: false,
        json: "c39391d6cc23b718f40cb3d1a3e817e10d46d70a39822804d1237a07f6555a2c",
        script: "5efafbda32819cab6d9a2b6b91d1265c03cab1cdbf025469ba404767c6373895",
        readme: "0a01612be81c74e2e326424b7526c7990f1c992992f9ccd5916b44390fcede7d",
    },
    Shipped {
        since: "0.5.0",
        network: &[],
        media: false,
        battery: false,
        load: false,
        json: "177a7f69c05b6a6a8123acfa66403e72fea2e490465d1cfb071ee027cf1d38f7",
        script: "5efafbda32819cab6d9a2b6b91d1265c03cab1cdbf025469ba404767c6373895",
        readme: "0a01612be81c74e2e326424b7526c7990f1c992992f9ccd5916b44390fcede7d",
    },
];

pub const CURRENT_WEATHER: &[Shipped] = &[Shipped {
    since: "0.5.0",
    network: &["geocoding-api.open-meteo.com", "api.open-meteo.com"],
    media: false,
    battery: false,
    load: false,
    json: "32fe8ab73d50a75ba508bfde91288fcd822d5ab668749b532c6f516db875bcf0",
    script: "10ec8fcf9f9842e956590009640225c4a412e86d2ab0b1a21be400d6e0460511",
    readme: "31f2c66351f493c4c95a17ef66008815c1bbd2cc81001505394c8483e6e8d4dc",
}];

pub const ROTATING_PRICES: &[Shipped] = &[Shipped {
    since: "0.5.0",
    network: &[
        "api.exchange.coinbase.com",
        "finnhub.io",
        "mapper.sparcero.com",
        "mifid.sparcero.com",
    ],
    media: false,
    battery: false,
    load: false,
    json: "2187cb0dc37d1ebea79b6137345b70a66ffd77afb99ed6b26c9a45f92ec98521",
    script: "15471b94ce33cd3350e7f9a7bb995f6cf5fe2bd7197a5acbc8b575100f77518a",
    readme: "8bcacfd6d508e963a7f4e0d572d9629b73d95fa7e20d7a72c8435170d2f6ba1e",
}];

pub const NOW_PLAYING: &[Shipped] = &[
    Shipped {
        since: "0.6.0",
        network: &[],
        media: true,
        battery: false,
        load: false,
        json: "1bf84487cebef9d6674fe2adfd347f6289d71a088abc75311c2bcf6428c26ce5",
        script: "2e345f0e763fa9e74058e403333959a78e53f6da53d5e293260219e9c2651836",
        readme: "83f8b4ba58143847ee5349c26e61e9fc261571da1aca4114e4b0f6c535bdf713",
    },
    Shipped {
        since: "0.7.0",
        network: &[],
        media: true,
        battery: false,
        load: false,
        json: "180850edad3031b7c18d1bce36da2876ead2aec8d40ead85f80fe570ddb894d3",
        script: "2afe42f3fa27b59761a70e7df32a6b3305bc7eac84a95c3395ad3fef0f033680",
        readme: "9cc212fe3abe8b5931bc4308bdee5af04bc86539d36dfb9ef084a95d4af35b27",
    },
];

pub const DEVICE_BATTERY: &[Shipped] = &[
    Shipped {
        since: "0.7.0",
        network: &[],
        media: false,
        battery: true,
        load: false,
        json: "a582e39e890ae956af3c7d7df8ba3c251cf1a6c701a917d7c33db754de5ff3fb",
        script: "e1299c8e3895f8ae5e0d4be8094dd679a282b4481444ea0c2dc583f6ef721d98",
        readme: "e89325ff3b4277fcdd1afe5ac588524e12fb4632404175ab096c7616ae2a3d3f",
    },
    Shipped {
        since: "0.8.0",
        network: &[],
        media: false,
        battery: true,
        load: false,
        json: "db0cc2337f16a45b612076ee4021837cc9b97594d18be3de60a28d4ef33d3972",
        script: "e1299c8e3895f8ae5e0d4be8094dd679a282b4481444ea0c2dc583f6ef721d98",
        readme: "1f7a80108f117788c01ba58aaf3622a4524fb63f324d338330896641002c13bc",
    },
];

pub const PC_LOAD: &[Shipped] = &[Shipped {
    since: "0.7.0",
    network: &[],
    media: false,
    battery: false,
    load: true,
    json: "ba53ce2ff34fb9d0dceff3bd4d03ebd87f831579fa44430a0aa86317ea9b0327",
    script: "bf81ea106375e08bc4e5d2661b958c929bc1c918b54e7cc2657dac2d7bde8325",
    readme: "d595ae61720e03a9934e126b6e5ea1846263f00a6eeb08bdd91ff15e19c430b0",
}];

pub const RAIN_SOON: &[Shipped] = &[Shipped {
    since: "0.8.0",
    network: &["geocoding-api.open-meteo.com", "api.open-meteo.com"],
    media: false,
    battery: false,
    load: false,
    json: "750b07e0712179ef6cac111dec20144c01184272858ae91be529413cda13aa38",
    script: "ef5aaa3f94e18a269f6e315e03a0fbdb9a693cb81b9f7e99fc6de699d84bad99",
    readme: "4824896af37aa88cd9c975b373a832fa13dd4382c6102b3ef31b826dbb5aa009",
}];

pub const COUNTDOWN: &[Shipped] = &[Shipped {
    since: "0.8.0",
    network: &[],
    media: false,
    battery: false,
    load: false,
    json: "703a58881c6c11337603a667d6a05339f53cb9e7a47a26657acf246d653afde7",
    script: "74ade2f89ecab60ed03ec4b1fe0fc37d7fcbdc9e2853ea2e998a080cafe3a555",
    readme: "7f4e6e3e4332fef514416dd5ffcb453e06024aa385b9d75886ee483d2d1d5035",
}];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Manifest;
    use crate::setup::BUNDLED;

    /// People with an earlier version only get a changed widget when its
    /// files of that version are known here.
    #[test]
    fn the_last_record_of_every_bundled_widget_is_the_one_in_the_repo() {
        for t in BUNDLED {
            let text = |name: &str| t.files.iter().find(|(n, _)| *n == name).unwrap().1;
            let m: Manifest = serde_json::from_str(text("widget.json")).unwrap();
            let last = t.shipped.last().unwrap();
            let same = t
                .files
                .iter()
                .all(|(name, text)| last.file(name) == Some(checksum(text).as_str()))
                && last.permissions() == m.permissions;
            assert!(
                same,
                "widgets/{} changed. In app/src/shipped.rs, add this record after \
                 the last one of it, and leave the others as they are:\n\
                 Shipped {{\n    since: \"the next version\",\n    network: &{:?},\n    \
                 media: {},\n    battery: {},\n    load: {},\n    json: \"{}\",\n    script: \"{}\",\n    readme: \"{}\",\n}},",
                t.id,
                m.permissions.network,
                m.permissions.media,
                m.permissions.battery,
                m.permissions.load,
                checksum(text("widget.json")),
                checksum(text("widget.js")),
                checksum(text("README.md")),
            );
        }
    }
}
