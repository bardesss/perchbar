// Countdown: the days until a date, or since. It counts days of the calendar,
// each as a whole day in UTC, so a day of 23 or 25 hours makes no difference.
const WEEKDAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August", "September",
  "October", "November", "December"];

// A day as a number: the next day is one more.
const dayNumber = (year, month, day) => Date.UTC(year, month - 1, day) / 86400000;
const isLeap = (year) => dayNumber(year, 3, 1) - dayNumber(year, 2, 28) === 2;

// "2027-07-15" as [2027, 7, 15], or null when there is no such day.
function parse(text) {
  if (!/^\d{4}-\d\d-\d\d$/.test(text ?? "")) return null;
  const date = new Date(`${text}T00:00:00Z`);
  const exists = !Number.isNaN(date.getTime()) && date.toISOString().startsWith(text);
  return exists ? text.split("-").map(Number) : null;
}

// The same day in another year. 29 February is the 28th when there is none.
function inYear(year, month, day) {
  return dayNumber(year, month, month === 2 && day === 29 && !isLeap(year) ? 28 : day);
}

function shorten(text, max) {
  const chars = [...text];
  return chars.length > max ? `${chars.slice(0, max - 1).join("").trim()}…` : text;
}

export default async function update({ settings, time }) {
  const date = parse(settings.date);
  if (!date) return { blocks: [{ type: "text", value: "Set a date", color: "muted" }] };

  const now = time.now();
  const today = dayNumber(now.year, now.month, now.day);
  const [year, month, day] = date;
  let target = dayNumber(year, month, day);
  if (settings.repeat && target < today) {
    target = inYear(now.year, month, day);
    if (target < today) target = inYear(now.year + 1, month, day);
  }

  const days = target - today;
  if (days < 0 && settings.hide) return { hide: "The date has passed" };
  const left = days === 0 ? "today" : days === 1 ? "tomorrow" : days > 0 ? `${days}d` : `${-days}d ago`;

  const on = new Date(target * 86400000);
  const full = `${WEEKDAYS[on.getUTCDay()]} ${on.getUTCDate()} ${MONTHS[on.getUTCMonth()]} ${on.getUTCFullYear()}`;
  const name = (settings.name ?? "").trim();
  // A long name must not push the days off the widget, or the date off the tooltip.
  return name
    ? { blocks: [{ type: "text", value: `${shorten(name, 60)} ${left}` }], tooltip: `${shorten(name, 400)}\n${full}` }
    : { blocks: [{ type: "text", value: left[0].toUpperCase() + left.slice(1) }], tooltip: full };
}
