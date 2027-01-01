// Which list of the sidebar everything is in. Whatever is on the taskbar is in
// the upper one, everything else is in the lower one, and nothing is in both.

import type { StateView } from "../api";

export type AvailableRow =
  /** A copy that is off. */
  | { kind: "instance"; id: string }
  /** Installed, without any copy. */
  | { kind: "widget"; id: string }
  /** A local widget whose folder is missing, without any copy. */
  | { kind: "missing"; id: string }
  /** One of Perchbar that is not used: a local widget has its id. */
  | { kind: "bundled"; id: string };

/** Groups and shown instances, in strip order. */
export function shownOrder(view: Pick<StateView, "order" | "groups" | "instances">): string[] {
  const hidden = new Set(view.instances.filter((i) => i.hidden).map((i) => i.id));
  return view.order.filter((id) => !hidden.has(id));
}

/** Sorted by name; `labels` as from instanceLabels. */
export function availableRows(view: StateView, labels: Record<string, string>): AvailableRow[] {
  const used = new Set(view.instances.map((i) => i.widget));
  const rows: { name: string; row: AvailableRow }[] = [
    ...view.instances
      .filter((i) => i.hidden)
      .map((i) => ({ name: labels[i.id] ?? i.widget, row: { kind: "instance" as const, id: i.id } })),
    ...view.widgets
      .filter((w) => !used.has(w.id))
      .map((w) => ({ name: w.name, row: { kind: "widget" as const, id: w.id } })),
    ...view.missingLocal
      .filter((m) => !used.has(m.id))
      .map((m) => ({ name: m.id, row: { kind: "missing" as const, id: m.id } })),
    ...[...view.widgets, ...view.missingLocal].flatMap(({ id, bundled }) =>
      bundled ? [{ name: bundled, row: { kind: "bundled" as const, id } }] : [],
    ),
  ];
  return rows.sort((a, b) => a.name.localeCompare(b.name)).map((r) => r.row);
}
