// PC Load: how busy this PC is. Perchbar gives the figures at the start of
// each run. It does not run while the taskbar is hidden or behind a
// full-screen app, the PC is locked or the screen is off.
const GB = 2 ** 30;
// Fixed, so the widget keeps its size when the figures change.
const METER_WIDTH = 54;
const SPEED_WIDTH = 62;
const DEGREES_WIDTH = 36;
// Perchbar remembers so many readings: about a minute.
const POINTS = 30;
const UNKNOWN = "–";
const UNITS = {
  Mbps: { perByte: 8 / 1e6, name: "Mbps", thousand: "Gbps" },
  "MB/s": { perByte: 1 / 1e6, name: "MB/s", thousand: "GB/s" },
};

// One decimal below 10, as more would only flicker.
function short(value) {
  const tenths = Math.round(value * 10) / 10;
  return String(tenths < 10 ? tenths : Math.round(value));
}

function speed(bytes, unit) {
  const value = bytes * unit.perByte;
  return value < 999.5 ? `${short(value)} ${unit.name}` : `${short(value / 1000)} ${unit.thousand}`;
}

const small = (value, width) => ({ type: "text", value, size: "small", width });

// A name and a percentage above a bar, or above a line of the last minute.
// `part` is null when it is not known.
function meter(name, part, past, settings) {
  const percent = Math.round((part ?? 0) * 100);
  const color = percent >= settings.warn ? "warn" : "accent";
  // A line needs two values.
  const values = past.length > 1 ? past : [part ?? 0, part ?? 0];
  return {
    type: "stack",
    top: small(`${name} ${part === null ? UNKNOWN : `${percent}%`}`, METER_WIDTH),
    bottom:
      settings.style === "Lines"
        ? { type: "spark", values, min: 0, max: 1, points: POINTS, color, width: METER_WIDTH }
        : { type: "bar", value: part ?? 0, color, width: METER_WIDTH },
  };
}

export default async function update({ settings, load }) {
  const { cpu, memory, network, disk, past } = load.now();
  const blocks = [];
  const tooltip = [];
  const percent = (part) => (part === null ? "unknown" : format.percent(part));

  if (settings.processor) {
    blocks.push(meter("CPU", cpu, past.cpu, settings));
    tooltip.push(`Processor: ${percent(cpu)}`);
  }
  if (settings.memory) {
    blocks.push(meter("RAM", memory && memory.used / memory.total, past.memory, settings));
    const size = memory && `${format.number(memory.used / GB, 1)} of ${format.number(memory.total / GB, 1)} GB`;
    tooltip.push(`Memory: ${size ?? "unknown"}`);
  }
  if (settings.graphics) {
    // Perchbar only reads it when a widget asks.
    const graphics = (await load.graphics()) ?? { busy: null, past: [] };
    blocks.push(meter("GPU", graphics.busy, graphics.past, settings));
    tooltip.push(`Graphics: ${percent(graphics.busy)}`);
  }
  if (settings.temperature) {
    const celsius = await load.graphicsTemperature();
    const fahrenheit = settings.degrees === "°F";
    const degrees = Math.round(fahrenheit ? (celsius ?? 0) * 1.8 + 32 : (celsius ?? 0));
    const text = celsius === null ? null : `${degrees} ${settings.degrees}`;
    blocks.push({ type: "stack", top: small("GPU", DEGREES_WIDTH), bottom: small(text ?? UNKNOWN, DEGREES_WIDTH) });
    tooltip.push(`Graphics temperature: ${text ?? "unknown"}`);
  }
  if (settings.disk) {
    blocks.push(meter("DISK", disk, past.disk, settings));
    tooltip.push(`Disk: ${percent(disk)}`);
  }
  if (settings.network) {
    const unit = UNITS[settings.unit] ?? UNITS.Mbps;
    const down = `↓ ${network ? speed(network.down, unit) : UNKNOWN}`;
    const up = `↑ ${network ? speed(network.up, unit) : UNKNOWN}`;
    blocks.push({ type: "stack", top: small(down, SPEED_WIDTH), bottom: small(up, SPEED_WIDTH) });
    // Windows told nothing at all, or only that there is no network.
    const none = memory ? "no connection" : "unknown";
    tooltip.push(`Network: ${network ? `${down}, ${up}` : none}`);
  }

  if (!blocks.length) {
    return {
      blocks: [{ type: "text", value: "PC load", color: "muted" }],
      tooltip: "Turn on a figure in the settings",
    };
  }
  return { blocks, tooltip: tooltip.join("\n") };
}
