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
