// The "Extra space at the edge" setting, in DIPs.

/** Largest offset. Matches EDGE_OFFSET_MAX in prefs.rs. */
export const OFFSET_MAX = 2000;

/** The offset a user typed, or null when it is not a whole number in range. */
export function parseOffset(text: string): number | null {
  const t = text.trim();
  if (!/^\d+$/.test(t)) return null;
  const n = Number(t);
  return n <= OFFSET_MAX ? n : null;
}
