// Weather: the temperature and conditions now in one place, from Open-Meteo.
// WMO weather codes per icon. "sun" becomes a moon at night.
const CONDITIONS = {
  sun: { 0: "Clear", 1: "Mostly clear" },
  cloud: { 2: "Partly cloudy", 3: "Overcast" },
  fog: { 45: "Fog", 48: "Freezing fog" },
  rain: { 51: "Light drizzle", 53: "Drizzle", 55: "Heavy drizzle", 56: "Freezing drizzle", 57: "Freezing drizzle",
    61: "Light rain", 63: "Rain", 65: "Heavy rain", 66: "Freezing rain", 67: "Freezing rain",
    80: "Light showers", 81: "Showers", 82: "Heavy showers" },
  snow: { 71: "Light snow", 73: "Snow", 75: "Heavy snow", 77: "Snow grains", 85: "Snow showers", 86: "Heavy snow showers" },
  storm: { 95: "Thunderstorm", 96: "Thunderstorm with hail", 97: "Heavy thunderstorm", 99: "Thunderstorm with hail" },
};

async function get(url) {
  const res = await fetch(url);
  if (!res.ok) throw new Error(`Open-Meteo returned HTTP ${res.status}`);
  return await res.json();
}

export default async function update({ settings, storage, time }) {
  const place = (settings.place ?? "").trim();
  if (!place) {
    return { blocks: [{ type: "icon", name: "cloud" }, { type: "text", value: "Set a place", color: "muted" }] };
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

  const units = settings.unit === "°F" ? "&temperature_unit=fahrenheit&wind_speed_unit=mph" : "";
  const data = await get(`https://api.open-meteo.com/v1/forecast?${spot.at}&timezone=auto&forecast_days=1${units}` +
    "&current=temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,wind_speed_10m,is_day" +
    "&daily=temperature_2m_max,temperature_2m_min");
  const now = data?.current;
  if (typeof now?.temperature_2m !== "number") throw new Error(`Open-Meteo sent no weather for ${spot.name}`);

  const icon = Object.keys(CONDITIONS).find((k) => CONDITIONS[k][now.weather_code]) ?? "cloud";
  const text = CONDITIONS[icon][now.weather_code] ?? "Unknown conditions";
  const name = icon === "sun" && now.is_day === 0 ? "moon" : icon;
  const [high, low] = [data.daily?.temperature_2m_max?.[0], data.daily?.temperature_2m_min?.[0]];
  // Leaves out a detail that Open-Meteo did not send.
  const line = (...parts) => parts.filter(([, v]) => typeof v === "number")
    .map(([label, v, unit]) => `${label} ${Math.round(v)}${unit}`).join(" · ");
  const tooltip = [
    `${spot.name} · ${text}`,
    line(["Feels like", now.apparent_temperature, "°"], ["High", high, "°"], ["Low", low, "°"]),
    line(["Wind", now.wind_speed_10m, units ? " mph" : " km/h"], ["Humidity", now.relative_humidity_2m, "%"]),
    `Updated ${time.now().hhmm} · Weather data by Open-Meteo.com`,
  ].filter(Boolean).join("\n");
  const value = `${Math.round(now.temperature_2m)}${settings.unit ?? "°C"}`;
  return { blocks: [{ type: "icon", name }, { type: "text", value }], tooltip };
}
