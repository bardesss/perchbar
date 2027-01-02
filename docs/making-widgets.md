# Making your own widget

A widget is a folder with two text files: `widget.json` says what the widget is, and `widget.js` says what it shows. Perchbar runs `widget.js` every so often and puts the result on the taskbar.

This guide starts with an empty folder and ends with the outside temperature on your taskbar. After that comes a reference for everything a widget can do. If you would rather have an AI assistant write the code, read steps 1 and 2 to see how loading works, then go to [Let an AI assistant write it](#let-an-ai-assistant-write-it).

You need Perchbar and a text editor. Notepad is enough.

## Your first widget

### 1. Make the folder

Make a folder anywhere, for example `Documents\outside-temperature`. Perchbar uses the folder where it is, so pick a place where it can stay.

Put a file named `widget.json` in it:

```json
{
  "id": "outside-temperature",
  "name": "Outside Temperature",
  "formatVersion": 1
}
```

And a file named `widget.js`:

```js
export default async function update() {
  return { blocks: [{ type: "text", value: "Hello" }] };
}
```

If you use Notepad, choose **All files** under **Save as type**. Otherwise you get `widget.json.txt`, which Perchbar does not find.

### 2. Put it on the taskbar

1. Click a widget on the taskbar to open the settings window.
2. Choose **Load from folder...** and pick your folder.
3. Perchbar shows what the widget asks for. Choose **Install**.
4. Your widget is now under **Available widgets**. Switch it on to put it on the taskbar.

After a moment the taskbar says "Hello".

### 3. Show the real temperature

Replace everything in `widget.json`. This version adds three settings and asks for access to one website, the free weather service [Open-Meteo](https://open-meteo.com):

```json
{
  "$schema": "https://raw.githubusercontent.com/bardesss/perchbar/main/schema/widget.schema.json",
  "id": "outside-temperature",
  "name": "Outside Temperature",
  "description": "The temperature outside, from Open-Meteo.",
  "author": "You",
  "version": "1.0.0",
  "formatVersion": 1,
  "refresh": 900,
  "settings": [
    { "key": "place", "label": "Name to show", "kind": "text", "default": "Amsterdam" },
    { "key": "latitude", "label": "Latitude", "kind": "number", "default": 52.37 },
    { "key": "longitude", "label": "Longitude", "kind": "number", "default": 4.89 }
  ],
  "permissions": {
    "network": ["api.open-meteo.com"]
  }
}
```

And replace everything in `widget.js`:

```js
export default async function update({ settings, time }) {
  const { place, latitude, longitude } = settings;

  const url =
    `https://api.open-meteo.com/v1/forecast?latitude=${latitude}` +
    `&longitude=${longitude}&current=temperature_2m`;
  const res = await fetch(url);
  if (!res.ok) throw new Error(`Open-Meteo returned HTTP ${res.status}`);

  const data = await res.json();
  const temperature = data.current?.temperature_2m;
  if (typeof temperature !== "number") throw new Error("Open-Meteo sent no temperature");

  return {
    blocks: [
      { type: "text", value: `${Math.round(temperature)}°C` },
      { type: "text", value: place, color: "muted" },
    ],
    tooltip: `${place}: ${temperature}°C, updated ${time.now().hhmm}`,
  };
}
```

Now open the settings of your widget and choose **Reload**. The widget asks for a website it did not ask for before, so it waits until you choose **Allow**. Then the temperature appears. Change the name, latitude and longitude in the settings to get your own town.

Both files are also in [`docs/examples/outside-temperature`](examples/outside-temperature).

### 4. Keep changing it

- **After a change in `widget.js`**, choose **Refresh now**. Perchbar reads the file again for every run.
- **After a change in `widget.json`**, choose **Reload**.

**Remove widget** takes the widget off Perchbar and deletes its settings. Your folder stays.

## widget.json

| Field | Needed | What it is |
|---|---|---|
| `id` | yes | A unique name in lowercase letters, digits and single hyphens, such as `my-widget`. |
| `name` | yes | The name people see. |
| `formatVersion` | yes | The number `1`. |
| `description` | no | One line about the widget. |
| `author` | no | Your name. |
| `version` | no | The version of your widget, as text. Without it: `"0.0.0"`. |
| `refresh` | no | Seconds between two runs, a whole number. Without it: 60. Lower than 10 becomes 10. A widget that shows [the load of the PC](#the-load-of-the-pc) can go down to 2. |
| `settings` | no | What people can fill in. See [Settings](#settings). |
| `permissions` | no | The websites the widget may reach, and whether it may see what is playing, the battery of Bluetooth devices or how busy the PC is. See [Websites and approval](#websites-and-approval), [What is playing](#what-is-playing), [Bluetooth batteries](#bluetooth-batteries) and [The load of the PC](#the-load-of-the-pc). |
| `$schema` | no | Lets editors such as VS Code check the file while you type. Copy the line from the example. |

Any other field is an error, so a typing mistake shows up right away. The full description is in [`widget.schema.json`](../schema/widget.schema.json).

### Settings

Each setting is one field in the settings window:

```json
{ "key": "unit", "label": "Unit", "kind": "select", "options": ["C", "F"], "default": "C" }
```

- `key`: the name in your code, here `settings.unit`.
- `label`: the text next to the field.
- `kind`: one of the kinds below.
- `default`: the value until someone changes it. Use the type from the table.
- `options`: the choices, for `select` only. People see them exactly as you write them.
- `required`: with `true`, the settings window does not accept an empty value.
- `suggest`: for a `list` only, what people can add with one click. See [Let people pick a device](#let-people-pick-a-device).

| Kind | In the settings window | In your code |
|---|---|---|
| `text` | A text field, up to 2000 characters | text |
| `number` | A number field | number |
| `select` | A list to choose one of `options` from | text |
| `toggle` | An on/off switch | `true` or `false` |
| `list` | Rows of text, up to 50 of 200 characters | array of text |
| `color` | A color picker | text such as `"#1a2b3c"` |
| `date` | A date field with a calendar, for the years 1000 to 9999. Needs a version of Perchbar newer than 0.7.0 | text such as `"2027-07-15"`, however the field shows it |
| `location` | A text field for a city or place, up to 200 characters | the text as typed, not coordinates |
| `secret` | A password field, up to 4096 characters | text |

A setting without a value and without a default is missing from `settings`, even when it is `required`. The widget still runs, so check for it. After a change in the settings the widget runs again at once, and its `storage` stays.

Perchbar 0.7.0 and older do not know the kind `date` and refuse a `widget.json` with it. Its `default` must be a date that exists, such as `"2027-07-15"`. The widget **Countdown** that comes with Perchbar is an example: [`widgets/countdown`](../widgets/countdown).

Use `secret` for API keys and passwords. A secret cannot have a `default`. Perchbar encrypts it and replaces it with `[secret]` in the log and in error messages, if it has at least 4 characters. Never write a key in `widget.js` or `widget.json`: anyone you give the folder to can read it.

## widget.js

The file exports one function. Perchbar calls it for every run and shows what it returns:

```js
export default async function update({ settings, storage, log, time, action }) {
  // ...
}
```

Every run starts from nothing: variables are gone the next time. Use `storage` to remember something.

It is plain modern JavaScript, with `Date`, `Math` and `JSON`. There is no web page and no Node.js, so `window`, `document`, `require`, `setTimeout`, `URL` and `URLSearchParams` do not exist. You cannot `import` other files. Use `encodeURIComponent` to put text in an address.

### What it returns

```json
{
  "blocks": [
    { "type": "icon", "name": "sun" },
    { "type": "text", "value": "21°C", "color": "up" }
  ],
  "tooltip": "Shown when you point at the widget"
}
```

`blocks` are the parts, from left to right. On a taskbar at the side of the screen they are stacked.

| Block | Fields | Shows |
|---|---|---|
| `text` | `value` (text), `size`: `"normal"` or `"small"`, `color`, `width`\*, `scroll`\*, `action`\*, `label`\*, `disabled`\* | Text |
| `icon` | `name` or `src`, `tint`, `color`, `action`\*, `label`\*, `disabled`\* | A built-in icon or your own |
| `bar` | `value` from 0 to 1, `width` (whole number, 32 by default, at most 200), `color`, `perSecond`\* | A progress bar |
| `ring` | `value` from 0 to 1, `color` | A round progress bar |
| `image`\* | `src`: the `cover` of a player, `action`, `label`, `disabled` | The cover of what is playing |
| `spark` | `values` (2 to 60 numbers), `color`, `width`\*\*, `min`\*\*, `max`\*\*, `points`\*\* | A small line chart, 32 pixels wide, drawn from the lowest to the highest value |
| `stack` | `top` and `bottom`, each one block | Two blocks above each other |

\* Needs Perchbar 0.6.0 or newer, see [Moving bars and long text](#moving-bars-and-long-text), [Buttons](#buttons) and [What is playing](#what-is-playing).

\*\* Needs Perchbar 0.7.0 or newer. `width` is a whole number from 8 to 200. `min` and `max` are the values at the bottom and the top, so a small change stays small. `points` is how many values fill the width, from 2 to 60: with fewer the line starts further to the right, and of more only the last ones are used.

- **Colors:** `"default"`, `"muted"`, `"up"` (green), `"down"` (red), `"warn"`, `"accent"` (your Windows accent color, in a lighter or darker shade where the taskbar needs it) or a code such as `"#1a2b3c"`. The names adapt to the light and dark theme.
- **Built-in icons:** `clock`, `globe`, `up`, `down`, `warning`, `battery`, `music`, `mail`, `sun`, `cloud`, `rain`, `moon`, `snow`, `storm`, `fog` and `bitcoin`. From Perchbar 0.6.0 also `play`, `pause`, `next` and `previous`, and from 0.7.0 `headset`, `mouse`, `keyboard` and `controller`. Any other name shows a dot.
- **Your own icon:** put an SVG or PNG file in the widget folder and use `{ "type": "icon", "src": "logo.svg" }`. With `"tint": true` the whole icon gets the block's color. Text inside an SVG is not drawn, so turn it into shapes first.

To show several things in turn, return `frames`. Each frame has its own `blocks` and `tooltip`, and `rotate` is the whole number of seconds per frame (6 by default, at least 2):

```json
{
  "frames": [
    { "blocks": [{ "type": "text", "value": "Tokyo 21:04" }] },
    { "blocks": [{ "type": "text", "value": "Paris 13:04" }] }
  ],
  "rotate": 8
}
```

#### Moving bars and long text

These need Perchbar 0.6.0 or newer:

- **`perSecond`** in a `bar` makes it move by itself between two runs. It is how much `value` changes each second, from -1 to 1: with `1 / 240` an empty bar is full after four minutes. The bar stops at 0 and 1.
- **`width`** in a `text` gives the text a fixed width, a whole number from 20 to 300, so the widget keeps its size when the text changes. Text that does not fit ends in `…`.
- **`scroll`**, with the value `true`, slides text that does not fit past once instead, each time its frame is shown. For a widget behind "+N", that starts when someone opens the "+N" button. It only works together with `width`. The frame stays until the end of the text has been shown, also when that takes longer than `rotate`. In a group, the next widget does not wait for it. Sliding uses more of the processor than anything else a widget can show, so make it a setting that is off by default.
- **`key`** goes next to `blocks` or `frames`, and is a text of at most 300 characters. When it differs from the last run, the widget starts again at its first frame. Use it for what the widget is about, such as the name of a song. Without a `key`, or with the same one, the frames keep taking turns as they were.

```json
{
  "frames": [
    { "blocks": [{ "type": "text", "value": "A long title that does not fit", "width": 90, "scroll": true }] },
    { "blocks": [{ "type": "bar", "value": 0.25, "perSecond": 0.004 }] }
  ],
  "key": "A long title that does not fit"
}
```

#### Nothing to show

A widget that has nothing to show can leave the taskbar for a while. It then returns only `hide`, with the reason. This needs Perchbar 0.7.0 or newer:

```json
{ "hide": "Nothing is playing" }
```

The widget takes no space on the taskbar, and a group skips it. It keeps running as always, and comes back as soon as it returns `blocks` or `frames` again. Until its first run is done, after Perchbar starts or a setting changes, it shows for a moment like any other widget. When a run fails, it stays hidden until the next run that works. The settings window shows the reason, so make it a short text of at most 120 characters that says why the widget is gone. `hide` without a reason, or next to other fields, is an error.

Some people will look for a widget that is gone, so make hiding a setting that is off by default.

#### Buttons

A `text`, `icon` or `image` block becomes a button when you give it an `action`. This needs Perchbar 0.6.0 or newer:

- **`action`** is the name your code gets when someone clicks the button, from 1 to 64 characters.
- **`label`** says what the button does, in at most 120 characters. People see it when they point at the button. Every button needs one.
- **`disabled`**, with the value `true`, is for a button that cannot be used now. It keeps its place but looks faded, and a click on it does nothing.

`label` and `disabled: true` without an `action` are an error.

A click runs the widget right away, with the name of the button in `action`. In every other run `action` is `null`. This widget counts up and down:

```js
export default async function update({ action, storage }) {
  let count = storage.get("count") ?? 0;
  if (action === "add") count += 1;
  if (action === "less" && count > 0) count -= 1;
  storage.set("count", count);

  return {
    blocks: [
      { type: "icon", name: "down", action: "less", label: "Count down", disabled: count === 0 },
      { type: "text", value: String(count) },
      { type: "icon", name: "up", action: "add", label: "Count up" },
    ],
  };
}
```

Every click is one run. A click during a run waits until that run is done, so a widget that takes long to run also reacts late to its buttons. By then the button may be disabled, so check in your code that the action still makes sense, like `count > 0` above. A click next to the buttons does what it does in every widget: it opens the settings, or shows the next widget of a group. A button inside a `stack` is an error.

### What you can use

**`fetch(url, options)`** gets something from a website. `options` can have `method`, `headers` and `body` (text). The answer has `ok`, `status`, `headers` (an object with lowercase names), `text()` and `json()`. When there is no connection, `fetch` throws an error. If a proxy is set in Windows, by hand or with a setup script, `fetch` uses it by itself. Finding it can take up to 3 seconds of the 10 that a run has. For example, with a setting `apiKey` of kind `secret`:

```js
if (!settings.apiKey) throw new Error("Fill in the API key in the settings");
const res = await fetch("https://api.example.com/v1/usage", {
  headers: { Authorization: `Bearer ${settings.apiKey}` },
});
if (!res.ok) throw new Error(`The service returned HTTP ${res.status}`);
const data = await res.json();
```

**`storage`** remembers values between runs. Every copy of the widget on the taskbar has its own.

- `storage.set("last", 42)` keeps anything that fits in JSON.
- `storage.get("last")` gives it back, or `null` if there is nothing.

**`time.now()`** gives the current time, `time.now("Asia/Tokyo")` the time in another [time zone](https://en.wikipedia.org/wiki/List_of_tz_database_time_zones). The result has `year`, `month` (1 to 12), `day`, `hour`, `minute`, `second`, `weekday` (`"Mon"`), `hhmm` (`"09:05"`) and `offsetMinutes` (minutes ahead of UTC).

**`format`** writes numbers:

- `format.number(1234.5, 1)` gives `1,234.5`. The second value is the number of decimals, 0 if you leave it out.
- `format.money(67120.41, "USD")` gives `$67,120`. Below 1000 you get two decimals. EUR and GBP also have a symbol; other currencies get their code at the end.
- `format.percent(0.42)` gives `42%`.

**`log("text", value)`** writes to the widget's log. `console.log`, `console.warn` and `console.error` do the same with a level.

**`action`** is the name of the button that was clicked, or `null` when the run did not start with a click. See [Buttons](#buttons).

**`media`** tells what is playing on this PC. It only exists with the permission for it. See [What is playing](#what-is-playing).

**`battery`** tells the battery levels of connected Bluetooth devices. It only exists with the permission for it. See [Bluetooth batteries](#bluetooth-batteries).

**`load`** tells how busy this PC is. It only exists with the permission for it. See [The load of the PC](#the-load-of-the-pc).

`fetch`, `format` and `console` always exist. `settings`, `storage`, `log`, `time`, `action`, `media`, `battery` and `load` come in through `update({ ... })`.

## Websites and approval

A widget can only reach the websites listed in `widget.json`:

```json
"permissions": { "network": ["api.open-meteo.com"] }
```

- Write only the name: no `https://`, no path, no `*`. `example.com` does not include `api.example.com`, so list each one.
- Only `https` addresses on the normal port work.
- A redirect to a website that is not in the list is blocked.
- Some headers are blocked, such as `Cookie`, `Host`, `Origin` and `Referer`.

Perchbar shows the list when you install the widget. If you add a website later, the widget stops after **Reload** until you choose **Allow**. Perchbar does not ask again when you remove a website or change `widget.js`.

A widget cannot read files on the PC or start programs. An older `widget.json` may still list `files` or `sources` under `permissions`. Perchbar ignores them, so you can delete those lines.

## What is playing

A widget can show what plays in Spotify, a browser and most other players, and control it with buttons. This needs Perchbar 0.6.0 or newer. It starts with a permission in `widget.json`:

```json
{
  "id": "my-player",
  "name": "My Player",
  "formatVersion": 1,
  "permissions": { "media": true }
}
```

When someone installs the widget, Perchbar says: "This widget can see what is playing on this PC, and control it when you click its buttons." If you add the permission later, the widget stops after **Reload** until they choose **Allow**. Titles can be private, so ask for it only when your widget shows them.

`media.sessions()` gives a list of players, the one that Windows sees as current first. Two players of the same app, such as two windows of a browser, can look the same to Perchbar: same state, position, duration and time of the last update. Then the order of those two stays as it was. The list is empty when there are none. It stays the same during a run. Each player has:

| Field | What it is |
|---|---|
| `id` | Text for the buttons below. It stays the same while the player is open. |
| `app` | The name Windows uses for the app, such as `SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify` |
| `appName` | The name people know, or empty text when Windows has none |
| `title`, `artist`, `album` | Text, empty when the player does not say. At most 500 characters. |
| `status` | `"playing"`, `"paused"` or `"stopped"` |
| `position`, `duration` | Seconds. The position is that of the start of the run. `duration` is 0 when the player does not say. |
| `canPlayPause`, `canNext`, `canPrevious` | `true` when the player allows it now |
| `cover` | The `src` for an `image` block, or `null` when there is no cover |

The widget runs every `refresh` seconds as always, and also shortly after something changes: a player comes or goes, another one becomes current, there is another title, artist, album, cover or duration, it starts, pauses or stops, someone jumps 2 seconds or more to another place in the song, or a button of the player can or can no longer be used. It does not run because time passes, so let the bar move by itself with `perSecond`. In a widget with this permission that counts from the start of the run, like `position`. After a failed run it waits for the normal next try.

An `image` block shows the cover: `{ "type": "image", "src": player.cover }`. It is a square of 32 pixels. Without a cover it shows the `music` icon in the same space. Your code cannot get the picture itself. A cover cannot be in a `stack`, and it can be a button.

These control a player. Each gives a promise of `true` when the player took the command, and `false` when it did not or did not answer within 2 seconds:

- `media.playPause(id)`
- `media.next(id)`
- `media.previous(id)`

There are two rules. They only work in a run that started with a click on a [button](#buttons) of your widget, and are an error in any other run. And each click is good for one call: more calls in the same run give `false` and do nothing. You do not have to show the result yourself, because the widget runs again when the player has changed.

```js
export default async function update({ media, action }) {
  const player = media.sessions()[0];
  if (!player) return { blocks: [{ type: "text", value: "Nothing playing" }] };

  if (action === "toggle") await media.playPause(player.id);
  if (action === "next") await media.next(player.id);

  const { title, position, duration, status } = player;
  const playing = status === "playing";
  return {
    blocks: [
      { type: "image", src: player.cover },
      {
        type: "stack",
        top: { type: "text", value: title, size: "small", width: 120 },
        bottom: {
          type: "bar",
          value: duration ? Math.min(position / duration, 1) : 0,
          perSecond: playing && duration ? Math.min(1 / duration, 1) : 0,
          width: 120,
        },
      },
      {
        type: "icon",
        name: playing ? "pause" : "play",
        action: "toggle",
        label: playing ? "Pause" : "Play",
        disabled: !player.canPlayPause,
      },
      { type: "icon", name: "next", action: "next", label: "Next", disabled: !player.canNext },
    ],
    tooltip: [title, player.artist].filter(Boolean).join(" by "),
    key: [...title].slice(0, 300).join(""),
  };
}
```

The widget **Now Playing** that comes with Perchbar is a complete example, with settings and with the title and artist in turn: [`widgets/now-playing`](../widgets/now-playing).

Perchbar itself never writes a title, artist or album to its log file. When your widget fails, that file only says what kind of error it was. The message is in the **Log** of the widget, which Perchbar forgets when it closes. What you give to `log`, `storage` or `fetch` does leave the widget, so leave titles out there.

## Bluetooth batteries

A widget can show the battery of the Bluetooth devices that are connected, such as a headset, a mouse or a keyboard. This needs Perchbar 0.7.0 or newer. It starts with a permission in `widget.json`:

```json
{
  "id": "my-batteries",
  "name": "My Batteries",
  "formatVersion": 1,
  "permissions": { "battery": true }
}
```

When someone installs the widget, Perchbar says: "This widget can see the names and battery levels of your connected Bluetooth devices." If you add the permission later, the widget stops after **Reload** until they choose **Allow**.

`battery.devices()` gives a list of devices, by name. It stays the same during a run. Each device has:

| Field | What it is |
|---|---|
| `name` | The name of the device. Two devices can have the same one. At most 200 characters. |
| `kind` | `"headset"` (also headphones and earbuds), `"mouse"`, `"keyboard"`, `"controller"` or `"other"` |
| `level` | A whole number from 0 to 100. Some devices only tell it in steps, such as 10. |

The list is empty when Bluetooth is off, when nothing is connected and when Windows does not answer. It can also be empty in the first run after Perchbar starts or the widget is switched on; the widget runs again as soon as the list is there. A device that does not tell Windows its level is not in it. Neither is one with a USB receiver of its own, or the battery of the laptop. Windows does not say whether a device is charging.

The widget runs every `refresh` seconds as always, and also shortly after a device comes or goes or a level changes. After a failed run it waits for the normal next try.

```js
export default async function update({ battery }) {
  const devices = battery.devices();
  if (!devices.length) return { hide: "No device is connected" };

  const lowest = devices.reduce((a, b) => (b.level < a.level ? b : a));
  const color = lowest.level <= 20 ? "warn" : "default";
  return {
    blocks: [
      { type: "icon", name: lowest.kind === "other" ? "battery" : lowest.kind, color },
      { type: "text", value: `${lowest.level}%`, color },
    ],
    tooltip: devices.map((d) => `${d.name}: ${d.level}%`).join("\n"),
  };
}
```

### Let people pick a device

A `list` setting can show the connected devices below its rows, so people do not have to type a name:

```json
{ "key": "devices", "label": "Devices", "kind": "list", "default": [], "suggest": "battery-devices" }
```

This needs a version of Perchbar newer than 0.7.0. Version 0.7.0 and older refuse a `widget.json` with `suggest`, so leave it out if your widget has to work there.

- `"battery-devices"` is the only value. It needs the `battery` permission, and any other `kind` than `list` is an error.
- A click adds the full name of the device and saves. People can still type a name, which they need for a device that is off.
- A device is left out when an entry of the list is in its name, in capitals or not. So compare the same way in your widget: `name.toLowerCase().includes(entry.toLowerCase())`.
- The devices only show while a widget with the `battery` permission is on the taskbar. Without one, the settings window says so.

Your code gets the list as always: an array of text.

The widget **Device Battery** that comes with Perchbar is a complete example, with settings: [`widgets/device-battery`](../widgets/device-battery).

The name of a device often holds the name of a person. Perchbar never writes it to its log file, and keeps the message of a failed run out of that file, as with [what is playing](#what-is-playing). What you give to `log`, `storage` or `fetch` does leave the widget, so leave names out there.

## The load of the PC

A widget can show how busy the PC is: the processor, the memory, the graphics, the disk and the network speed, and the temperature of the graphics. This needs Perchbar 0.7.0 or newer. It starts with a permission in `widget.json`:

```json
{
  "id": "my-load",
  "name": "My Load",
  "formatVersion": 1,
  "refresh": 2,
  "permissions": { "load": true }
}
```

When someone installs the widget, Perchbar says: "This widget can see how busy this PC is: processor, memory, graphics, disk and network speed, and the temperature of the graphics. It cannot see which programs or websites." If you add the permission later, the widget stops after **Reload** until they choose **Allow**.

`load.now()` gives the figures of the moment the run started. It stays the same during a run:

| Field | What it is |
|---|---|
| `cpu` | How busy all processors together were since the reading before, from 0 to 1 |
| `memory` | `{ used, total }`, in bytes |
| `network` | `{ down, up }`, in bytes per second over the same time. It is the sum of all Wi-Fi and cable connections, so copying a file to another PC at home counts too. |
| `disk` | The part of that time that the busiest disk worked, from 0 to 1 |
| `past` | `{ cpu, memory, disk }`: for each a list of the last readings, from 0 to 1 and oldest first. The last one is that of now. |

Each of them is `null` when Windows does not tell it, and its list in `past` is then empty. `network` is also `null` without a connection.

`load.graphics()` gives a promise of how busy the graphics are: `{ busy, past }`, or `null` when Windows does not tell. `busy` is the busiest part of the busiest graphics chip, from 0 to 1, as in Task Manager. Call it only when you show it, as it takes more work than all the rest. The first time it takes about a second.

`load.graphicsTemperature()` gives a promise of the temperature of the graphics in degrees Celsius, of the warmest chip when there are more, or `null` when Windows does not tell. Not every graphics chip has one. Call this too only when you show it.

A list in `past` goes back about a minute and has at most 30 readings, which is what a `refresh` of 2 gives. With a longer `refresh` it has fewer. It starts again after 15 seconds without a reading, so with a `refresh` of 15 or more it has only the reading of now. Perchbar keeps it in memory and not in a file. To draw it, give a [`spark`](#what-it-returns) a fixed scale with `min: 0`, `max: 1` and `points: 30`.

With this permission `refresh` can go down to 2. If the widget also contacts websites it stays at 10 or more, because they would be asked as often. A widget with this permission does not run while its group shows another widget, while it is behind "+N", and while the taskbar is hidden or behind a full-screen app, the PC is locked or the screen is off. After that it runs again at once. Perchbar looks for a full-screen app every 5 seconds, so this can start and end that much later. A full-screen app on another screen does not stop the widget, and neither does [`hide`](#nothing-to-show) while the taskbar is there. Its first run always comes, and **Refresh now** and a click on a button always work.

```js
export default async function update({ load }) {
  const { cpu, memory } = load.now();
  if (cpu === null || memory === null) return { blocks: [{ type: "text", value: "–" }] };

  return {
    blocks: [
      { type: "text", value: format.percent(cpu), width: 32, color: cpu >= 0.9 ? "warn" : "default" },
      { type: "bar", value: cpu },
    ],
    tooltip: `Memory: ${format.percent(memory.used / memory.total)} in use`,
  };
}
```

Give a text that changes this often a fixed `width`, so the widget does not move the ones next to it. When the widget fails, the log file of Perchbar only says what kind of error it was, as with [what is playing](#what-is-playing). The widget **PC Load** that comes with Perchbar is a complete example, with settings: [`widgets/pc-load`](../widgets/pc-load).

## Limits

| Limit | What happens above it |
|---|---|
| 10 seconds per run, downloads included | The run fails: `widget timed out` |
| 32 MB of memory | The run fails, usually with `widget ran out of memory` |
| 2 MB per download, 8 MB per run | `fetch` fails |
| 4 downloads at the same time | The rest wait their turn |
| 5 redirects per download | `fetch` fails |
| 64 KB of storage | `storage.set` fails and keeps the old value |
| 16 frames, 8 blocks per frame | The run fails: `bad output` |
| 128 KB of returned data | The run fails: `output too large` |
| 120 characters per text, `label` or `hide`, 500 per tooltip | The text is cut off |
| 64 characters per `action` | The run fails: `bad output` |
| 5 clicks waiting for their run | More clicks are dropped |
| 60 values in a `spark` | The last 60 are used |
| 200 log lines per run, 1 KB per line | More lines are dropped, longer lines are cut off |
| 64 KB for `widget.json`, 1 MB for `widget.js` | The widget does not load |
| 256 KB per icon, PNG up to 1024 pixels wide and high | A dot instead of the icon |

## When something goes wrong

- **A warning icon** means the widget has not worked yet or waits for **Allow**. Point at it to read why.
- **An old value** with "Not updated since" in the tooltip means the last run failed. The reason is in the log.

To see the log, open the widget's settings and open **Log** at the bottom. It holds the newest 200 lines: your own `log` lines and every failed run. After a failure Perchbar waits longer before each new try, up to 10 minutes. A widget with a `refresh` above 600 waits its normal `refresh`, except when there was no internet connection: then it tries again after 10 minutes. **Refresh now** tries at once.

| Message | What to do |
|---|---|
| `There is no widget.json in this folder` | Pick the folder that has the file in it, and check that it is not named `widget.json.txt`. |
| `invalid JSON` | Look at the line in the message. Often it is a missing or extra comma. |
| `Waiting for permission review` | Open the widget's settings and choose **Allow**. |
| `host not allowed` | Add the website to `permissions`, then **Reload** and **Allow**. |
| `bad output` | Compare what you return with [What it returns](#what-it-returns). A number in a `text` block has to be text: `String(5)`, not `5`. |
| `script error` | There is a mistake in your code. The rest of the message says what and on which line of `widget.js`. |

Give people a clear message yourself with `throw new Error("Add a city in the settings")`. The settings window and the tooltip then show only that text. The log has the line in `widget.js` as well.

## Let an AI assistant write it

Copy this prompt, fill in the first line, and give it to ChatGPT, Claude, Copilot or any other assistant. If it cannot open links, paste the text of this guide under the prompt.

```text
Make a Perchbar widget that shows: <describe what you want to see, and where the data comes from if you know>

Perchbar shows small widgets in the Windows 11 taskbar. Read this guide first and use only what it describes:
https://raw.githubusercontent.com/bardesss/perchbar/main/docs/making-widgets.md

Give me two complete files, widget.json and widget.js.

The result is right when:
- widget.json has only fields from the guide, and lists the exact name of every website the code reaches.
- update() returns blocks or frames as the guide describes, with a tooltip. It is short enough for a taskbar: about 20 characters.
- things I may want to change are settings, and API keys are settings of kind "secret".
- a missing setting, a failed download or an unexpected answer throws an Error with a message I can understand.
- it stays within the limits in the guide, and refresh is no faster than the data changes.

If the data needs an account or a key, tell me where to get it. If you are not sure what a website's answer looks like, say so and add a log line that shows it.
Then tell me what I will see on the taskbar.
```

Save the two files in a folder and load it as in [step 2](#2-put-it-on-the-taskbar). If it does not work, copy the lines from the widget's log back to the assistant.

Look at what the widget asks for before you choose **Install** or **Allow**. A widget can send what you type in its settings to the websites in that list, so check that you know them.
