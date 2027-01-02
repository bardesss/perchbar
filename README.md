<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/perchbar-logo-dark.svg">
    <img src="docs/brand/perchbar-logo-light.svg" width="440" alt="Perchbar">
  </picture>
</h1>

<p align="center">
  <b>Live widgets on your Windows 11 taskbar. Pick one, tweak it, or build your own.</b>
</p>

<p align="center">
  <a href="https://github.com/bardesss/perchbar/actions/workflows/ci.yml"><img src="https://github.com/bardesss/perchbar/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT license"></a>
  <img src="https://img.shields.io/badge/Windows-11-0078D4.svg" alt="Windows 11">
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/strip-dark.png">
    <img src="docs/images/strip-light.png" width="490" alt="Perchbar widgets on the taskbar: the Bitcoin price, a song with its cover, progress and buttons, the weather and the time in Tokyo">
  </picture>
  <br>
  <sub>Drawn by Perchbar's own renderer. These widgets all come with Perchbar; the song and the numbers are made up.</sub>
</p>

Windows already puts weather and stock prices on your taskbar. Perchbar lets you decide what goes there instead: the Bitcoin price, the time in Tokyo, the song that is playing, your headphones' battery. Widgets sit next to the clock and look like they shipped with Windows.

## Why Perchbar

- **Looks native.** System font, light and dark theme, correct scaling at every DPI. No floating window, no frame, no box that doesn't match.
- **Stays out of the way.** Widgets never cover your app buttons. When space runs out, the rest fold into a small "+N" button.
- **Light.** Native rendering instead of a browser engine. Idle CPU is about zero and memory stays well under 100 MB.
- **Survives Explorer.** Explorer restarts, taskbar moves, monitor and DPI changes: the strip reattaches by itself.
- **Safe to try new widgets.** Every widget runs in a sandbox. It can only reach the websites it declares, and see what is playing, your Bluetooth devices or how busy your PC is only if you approve that. It has time and memory limits, so a broken widget shows an error instead of taking anything down.

## What you can put on it

| Widget | What it shows |
|---|---|
| Bitcoin price | Live price for BTC, ETH, SOL, XRP or DOGE in USD, EUR or GBP, green or red with a small trend line |
| World clock | The time in any number of cities, taking turns in one spot |
| Rotating prices | Coins and stocks cycling in one spot, green or red. Coins work right away; US stocks need your own free [Finnhub](https://finnhub.io) key and European stocks your own free [Sparcero](https://sparcero.com) key |
| Weather | The temperature and conditions now in a place you choose. [Weather data by Open-Meteo.com](https://open-meteo.com/) |
| Now playing | The song in Spotify or any other player, with its cover, progress and buttons to pause and skip |
| Device battery | Battery of your Bluetooth headset, mouse, keyboard or controller, for one device or several, in another color when it is low. Only for devices that tell Windows their level |
| PC load | How busy your processor and memory are and how fast your network is, every 2 seconds. Also your graphics, their temperature and your disk if you like, as bars or as lines of the last minute. In another color from 90%, or the percentage you set |
| Rain soon | When rain or snow starts or stops in a place you choose, up to 4 hours ahead. A forecast in steps of 15 minutes, not radar. [Weather data by Open-Meteo.com](https://open-meteo.com/) |
| Countdown | How many days are left until a date you choose, once or every year |
| Focus timer | Time to work and time for a break, in turn *(coming soon)* |
| GitHub | Builds that failed and reviews that wait for you *(coming soon)* |

Run the same widget more than once (a clock for each office), or group several widgets so they take turns in one spot.

## Settings

Click a widget to open its settings (a click on a group moves it to the next widget; right-click and choose **Widget settings** instead). **Open Perchbar settings** in the same menu opens the window without a widget picked. From there you add, configure, reorder, group and hide widgets, and turn **Start with Windows** on or off. Perchbar makes room for other apps' widgets on the taskbar by itself; **Extra space at the edge** keeps extra pixels free on top of that. With **Position on the taskbar** you put the strip next to the tray or on the left side of a taskbar with centered icons. The small dots under a widget or group show that it takes turns, and which turn is on screen; turn off **Show dots under rotating widgets** to hide them everywhere. The taskbar can be on any edge of the screen: on the left or right edge the widgets are stacked, and the left side becomes the top. If there is no room for the strip, or every widget on it is hidden because it has nothing to show, start Perchbar again to open its settings. API keys and other secrets are encrypted for your Windows account and never written to the settings file.

Perchbar looks for a new version once a day and tells you when there is one. You choose when to install it with **Install** in the settings window. **Install updates automatically** does it for you and is off until you turn it on. Perchbar then installs a new version when nobody has used the mouse or keyboard for 10 minutes and the settings window is closed, or else the next time it starts. It then tells you about a new version beforehand only if the download has failed three times. It shows no window while it installs, also not over a game or a full-screen video; your widgets are gone for about 15 seconds. If an installation fails, Perchbar tries once more after at least a day, then tells you and leaves that version to you. The version from the Microsoft Store is updated by the Store.

Widgets and updates use the proxy that is set in Windows (**Settings > Network & internet > Proxy**). Perchbar follows the order of Windows: **Automatically detect settings**, then the setup script, then the proxy you set by hand, except for the addresses you excluded there, then no proxy. A change works without a restart. If Windows needs more than 3 seconds to find or fetch a setup script, Perchbar goes on without its answer and uses it once it is there. If a script names several proxies and the first cannot be reached, Perchbar tries the next. A SOCKS proxy set by hand works too, as `socks=proxy:1080`. Perchbar then uses version 4a, in which the proxy looks up the names of the websites. A proxy that knows only version 4 or only version 5 does not work: Windows does not keep an address that starts with `socks5://`. From a setup script Perchbar can use `PROXY`, `HTTPS`, `SOCKS` (as version 4a) and `DIRECT`; Windows leaves out `SOCKS5` and `SOCKS4`. Perchbar cannot sign in to a proxy that asks for a name and password. A proxy in the environment variable `HTTPS_PROXY` or `ALL_PROXY` comes before the one in Windows.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/settings-dark.png">
    <img src="docs/images/settings-light.png" width="640" alt="The Perchbar settings window with the widgets on the taskbar, the available widgets and the settings of Now Playing">
  </picture>
</p>

## Make your own

A widget is a folder with two small files. This one shows the time in a city:

```js
export default async function update({ settings, time }) {
  const t = time.now("Asia/Tokyo");
  return {
    blocks: [{ type: "text", value: `Tokyo ${t.hhmm}` }],
    tooltip: `Tokyo · ${t.weekday}`,
  };
}
```

**[Making your own widget](docs/making-widgets.md)** takes you from an empty folder to a widget on the taskbar, and lists everything a widget can do.

You don't need to be a developer. The guide has a prompt for your own AI assistant (ChatGPT, Claude, Copilot or any other). The templates in [`widgets/`](widgets) are good examples. Bring your own icon too: drop an SVG or PNG in the widget folder, and Perchbar can tint it to match the taskbar.

To try your widget, open the settings window and choose **Load from folder...**. Perchbar shows which websites the widget may reach and whether it can see what is playing, and installs it only after you approve. Then switch it on under **Available widgets** to put it on the taskbar. The folder is used where it is, so after an edit you press **Reload** and see the change. If an edit asks for a new website, or to see what is playing, the widget waits until you choose **Allow**. **Remove widget** takes it off Perchbar but never deletes your folder.

A widget folder you copy by hand into Perchbar's `widgets` folder also needs one **Allow** before it can use the network or see what is playing. The built-in templates are approved for you. When an update changes one of them, Perchbar replaces its files, unless you changed `widget.json` or `widget.js`. If the new version wants more than before, it waits for **Allow**. An approval is for one folder. Another folder with the same `id`, or the same folder under another name, needs **Allow** again. When you change the files in a folder that you allowed before, Perchbar asks again only if the widget wants more than that.

When a new version brings a widget with the same `id` as one you loaded from a folder, yours keeps its place on the taskbar. The settings window tells you. To use the one of Perchbar, choose **Remove widget** on the page of yours. **Load from folder...** also lets your widget take the place of one of Perchbar: it asks first, and keeps the places and settings on your taskbar. API keys that you saved for the one of Perchbar are deleted, so your widget never gets them. The question says so. **Remove widget** deletes those copies with their settings and brings the one of Perchbar back; enter your keys again then. To use both, give yours another `id`.

## Status

Perchbar is in early development. The taskbar strip, the sandbox, the settings window and nine widgets work today: Bitcoin price, World clock, Rotating prices, Weather, Now playing, Device battery, PC load, Rain soon and Countdown. Next up:

1. A [catalog](https://github.com/bardesss/perchbar/issues/43) of widgets made by others, which you browse and install from the app. A button to share your own widget comes with it or later.
2. The widgets marked *coming soon* in the table above: Focus timer and GitHub.

## Install

Download the latest installer from [Releases](https://github.com/bardesss/perchbar/releases). Files with `arm64` in the name are for PCs with an ARM processor, such as Snapdragon laptops; `x64` is for all others. The installer needs no admin rights. Each release lists SHA-256 checksums in `SHA256SUMS.txt`.

Perchbar asks GitHub once a day whether there is a new version. You can turn that off in the settings window. It installs a new version only when you choose **Install** there, or by itself if you turn on **Install updates automatically**.

From version 0.6.0 on, GitHub records which commit of this repository each installer was built from. With the [GitHub CLI](https://cli.github.com) you can check that the file you downloaded is one of those:

```bash
gh attestation verify Perchbar-0.6.0-x64-setup.exe --repo bardesss/perchbar
```

This shows where the file comes from and that nobody changed it since. It does not say anything about what the program does.

The builds are not code-signed yet, so Windows SmartScreen may say "Windows protected your PC" the first time. Choose **More info**, then **Run anyway**.

## Build from source

You need Windows 11, [Rust](https://rustup.rs) and [Node.js](https://nodejs.org) 22 or newer. On an ARM PC, also install the C++ ARM64 build tools and Clang from the Visual Studio Build Tools.

```bash
git clone https://github.com/bardesss/perchbar.git
cd perchbar
npm --prefix ui ci
npm --prefix ui run build
cargo run -p perchbar --release
```

The settings window is built from `ui/` into `ui/dist`, which the Rust build embeds. Run the two npm commands again after changing anything in `ui/`.

On first start you get a Bitcoin price and a world clock, and Perchbar turns on Start with Windows (switch it off in the settings window). Perchbar keeps its files in `%APPDATA%\Perchbar`: the widget list in `instances.json`, encrypted secrets in `secrets\` and the log in `perchbar.log`. Set `PERCHBAR_DATA_DIR` to use another folder while you test; such runs never register themselves to start with Windows.

## Security

Widgets are sandboxed: HTTPS only, to the exact hosts listed in their manifest, with limits on time, memory, output size and downloads. Found a hole? Please report it privately; see [SECURITY.md](SECURITY.md).

## Privacy

Perchbar collects nothing about you and has no account or tracking. Widgets contact the websites they list, and Perchbar asks GitHub for new versions. See [PRIVACY.md](PRIVACY.md).

## License

[MIT](LICENSE)
