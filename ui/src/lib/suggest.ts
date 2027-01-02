// Which connected devices a list still has to offer.

import type { BatteryDevice } from "../api";

export interface Suggestion extends BatteryDevice {
  /** Two devices can have the same name. */
  key: string;
}

/**
 * The devices that no entry stands for. An entry stands for every device
 * with that text in its name, as in widgets/device-battery/widget.js.
 */
export function notInList(devices: BatteryDevice[], entries: string[]): Suggestion[] {
  const wanted = entries.map((e) => e.trim().toLowerCase()).filter((e) => e !== "");
  const seen = new Map<string, number>();
  return devices
    .map((d) => {
      const n = seen.get(d.name) ?? 0;
      seen.set(d.name, n + 1);
      return { ...d, key: `${n}:${d.name}` };
    })
    .filter((d) => !wanted.some((w) => d.name.toLowerCase().includes(w)));
}
