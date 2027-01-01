// Device Battery: the level of each connected Bluetooth device. Perchbar runs
// it again when a device comes or goes and when a level changes.
const ICONS = {
  headset: "headset",
  mouse: "mouse",
  keyboard: "keyboard",
  controller: "controller",
  other: "battery",
};
// A frame has room for 8 blocks, and a device takes two.
const SIDE_BY_SIDE = 4;
const MAX_FRAMES = 16;
const MAX_NAME = 20;

// The devices in the order of the list, or all of them without one. A device
// that two rows name is there once.
function choose(devices, rows) {
  const wanted = (rows ?? []).map((row) => row.trim().toLowerCase()).filter(Boolean);
  if (!wanted.length) return devices;
  const found = wanted.flatMap((w) => devices.filter((d) => d.name.toLowerCase().includes(w)));
  return [...new Set(found)];
}

// Spread, so no character is cut in half.
function short(name) {
  const chars = [...name];
  return chars.length > MAX_NAME ? `${chars.slice(0, MAX_NAME - 1).join("").trimEnd()}…` : name;
}

function blocks({ name, kind, level }, settings) {
  const color = level <= (settings.low ?? 20) ? "warn" : "default";
  const value = settings.names ? `${short(name)} ${level}%` : `${level}%`;
  return [
    { type: "icon", name: ICONS[kind] ?? "battery", color },
    { type: "text", value, color },
  ];
}

export default async function update({ settings, battery }) {
  const all = battery.devices();
  const devices = choose(all, settings.devices);
  if (!devices.length) {
    const tooltip = all.length
      ? "None of the chosen devices is connected"
      : "No Bluetooth device with a battery level is connected";
    if (settings.hide) return { hide: tooltip };
    return { blocks: [{ type: "icon", name: "battery", color: "muted" }], tooltip };
  }

  const size = settings.show === "In turn" ? 1 : SIDE_BY_SIDE;
  const frames = [];
  for (let i = 0; i < devices.length && frames.length < MAX_FRAMES; i += size) {
    const shown = devices.slice(i, i + size);
    frames.push({
      blocks: shown.flatMap((d) => blocks(d, settings)),
      tooltip: shown.map((d) => `${d.name}: ${d.level}%`).join("\n"),
    });
  }
  return { frames, rotate: 6 };
}
