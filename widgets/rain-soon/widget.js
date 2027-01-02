// Rain Soon: when rain or snow starts or stops in one place, from Open-Meteo.
const QUARTER = 15 * 60;
// Less than this in a quarter of an hour, in mm of water, counts as dry.
const TRACE = 0.1;

async function get(url) {
  const res = await fetch(url);
  if (!res.ok) throw new Error(`Open-Meteo returned HTTP ${res.status}`);
  return await res.json();
}

// The quarters from now until `until`, or null when one of them is missing.
// A value is what falls in the 15 minutes before its time.
function quartersUntil(until, now, data) {
  const { time, precipitation, snowfall } = data?.minutely_15 ?? {};
  if (!Array.isArray(time)) return null;
  const list = time
    .map((end, i) => ({ start: end - QUARTER, end, mm: precipitation?.[i], cm: snowfall?.[i] }))
    .filter((q) => q.end > now && q.start < until);
  const complete = list.length > 0 && list[0].start <= now && list.at(-1).end >= until &&
    list.every((q, i) => typeof q.mm === "number" && typeof q.cm === "number" &&
      (i === 0 || q.start === list[i - 1].end));
  return complete ? list : null;
}

// Rounded to 5 minutes: the forecast is no more precise than that.
function duration(seconds) {
  const minutes = Math.max(5, Math.round(seconds / 300) * 5);
  const [h, min] = [Math.floor(minutes / 60), minutes % 60];
  return [h && `${h} h`, min && `${min} min`].filter(Boolean).join(" ");
}

export default async function update({ settings, storage, time }) {
  const place = (settings.place ?? "").trim();
  if (!place) {
    return { blocks: [{ type: "icon", name: "rain" }, { type: "text", value: "Set a place", color: "muted" }] };
  }

  // Look a place up once and remember where it is until the setting changes.
  let spot = storage.get("spot");
  if (spot?.place !== place) {
    const search = `https://geocoding-api.open-meteo.com/v1/search?count=1&name=${encodeURIComponent(place)}`;
    const found = (await get(search))?.results?.[0];
    if (!found) throw new Error(`Cannot find "${place}". Try the English name, or add a country: Paris, France`);
    const name = [found.name, found.country].filter(Boolean).join(", ");
    spot = { place, name, at: `latitude=${found.latitude.toFixed(2)}&longitude=${found.longitude.toFixed(2)}` };
    storage.set("spot", spot);
  }

  const hours = parseInt(settings.ahead, 10) || 2;
  // Four quarters more than that: the first is often over, and the answer can be a little old.
  const data = await get(`https://api.open-meteo.com/v1/forecast?${spot.at}&timeformat=unixtime` +
    `&minutely_15=precipitation,snowfall&forecast_minutely_15=${hours * 4 + 4}`);
  const now = Date.now() / 1000;
  const until = now + hours * 3600;
  const quarters = quartersUntil(until, now, data);
  if (!quarters) throw new Error(`Open-Meteo sent no complete forecast for ${spot.name}`);

  const ahead = hours === 1 ? "the next hour" : `the next ${hours} hours`;
  const show = (name, value, ...lines) => ({
    blocks: [{ type: "icon", name }, { type: "text", value }],
    tooltip: [spot.name, ...lines, `Updated ${time.now().hhmm} · Weather data by Open-Meteo.com`].join("\n"),
  });

  const wet = (q) => q.mm >= TRACE;
  const first = quarters.findIndex(wet);
  if (first < 0) {
    const dry = `No rain or snow expected in ${ahead}`;
    return settings.hide ? { hide: dry } : show("cloud", "Dry", dry);
  }

  const after = quarters.findIndex((q, i) => i > first && !wet(q));
  const spell = quarters.slice(first, after < 0 ? undefined : after);
  const { start, mm, cm } = spell[0];
  const end = spell.at(-1).end;
  const stops = end <= until;
  const falling = start <= now;

  // 0.7 cm of snow is 1 mm of water. Snow when at least half of it is.
  const kind = cm / 0.7 >= mm / 2 ? "snow" : "rain";
  const Kind = kind === "snow" ? "Snow" : "Rain";
  const sum = (key) => spell.reduce((total, q) => total + q[key], 0);
  const snow = sum("cm") >= 0.05 ? ` of water, with ${sum("cm").toFixed(1)} cm of snow` : "";
  const amount = `About ${falling ? "another " : ""}${sum("mm").toFixed(1)} mm${snow}${stops ? "" : " in that time"}`;

  if (!falling) {
    const rest = stops ? `stops in about ${duration(end - now)}` : `does not stop in ${ahead}`;
    const from = duration(start - now);
    return show(kind, `in ${from}`, `${Kind} starts in about ${from} and ${rest}`, amount);
  }
  if (!stops) return show(kind, `for ${hours}+ h`, `${Kind} now, not expected to stop in ${ahead}`, amount);
  return show(kind, `stops in ${duration(end - now)}`, `${Kind} now, stops in about ${duration(end - now)}`, amount);
}
