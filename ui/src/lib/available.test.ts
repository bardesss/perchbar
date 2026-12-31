import { expect, test } from "vitest";
import type { InstanceView, StateView, WidgetView } from "../api";
import { availableRows, shownOrder } from "./available";
import { instanceLabels } from "./form";
import { moveBy } from "./order";

const inst = (id: string, widget: string, hidden = false) => ({ id, widget, hidden }) as InstanceView;
const widget = (id: string, name: string) => ({ id, name }) as WidgetView;

function state(part: Partial<StateView>): StateView {
  return { widgets: [], missingLocal: [], instances: [], groups: [], order: [], ...part } as StateView;
}

const rows = (view: StateView) => availableRows(view, instanceLabels(view.instances, view.widgets));

test("the taskbar order has groups and shown widgets only", () => {
  const view = state({
    instances: [inst("a", "w"), inst("b", "w", true), inst("c", "w"), inst("d", "w")],
    groups: [{ id: "g", members: ["c", "d"], interval: 8 }],
    order: ["a", "b", "g"],
  });
  expect(shownOrder(view)).toEqual(["a", "g"]);
});

test("a move skips a hidden widget", () => {
  const view = state({
    instances: [inst("a", "w"), inst("hidden", "w", true), inst("c", "w")],
    order: ["a", "hidden", "c"],
  });
  expect(moveBy(shownOrder(view), "a", 1)).toEqual(["c", "a"]);
});

test("with one copy on and one off only the copy is available", () => {
  const view = state({
    widgets: [widget("clock", "Clock")],
    instances: [inst("on", "clock"), inst("off", "clock", true)],
  });
  expect(rows(view)).toEqual([{ kind: "instance", id: "off" }]);
});

test("a widget without copies is available, one that is on is not", () => {
  const view = state({
    widgets: [widget("clock", "Clock"), widget("weather", "Weather")],
    instances: [inst("a", "weather")],
  });
  expect(rows(view)).toEqual([{ kind: "widget", id: "clock" }]);
});

test("a missing widget is listed itself only without copies", () => {
  const missingLocal = [{ id: "mine", folder: "C:\\mine" }];
  expect(rows(state({ missingLocal }))).toEqual([{ kind: "missing", id: "mine" }]);
  const hidden = state({ missingLocal, instances: [inst("a", "mine", true)] });
  expect(rows(hidden)).toEqual([{ kind: "instance", id: "a" }]);
});

test("available widgets are sorted by name", () => {
  const view = state({
    widgets: [widget("weather", "Weather"), widget("clock", "Clock"), widget("btc", "Bitcoin Price")],
    instances: [inst("w", "weather", true), inst("c", "clock", true)],
  });
  expect(rows(view)).toEqual([
    { kind: "widget", id: "btc" },
    { kind: "instance", id: "c" },
    { kind: "instance", id: "w" },
  ]);
});
