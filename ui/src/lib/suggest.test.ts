import { expect, test } from "vitest";
import type { BatteryDevice } from "../api";
import { notInList } from "./suggest";

const device = (name: string, level = 50): BatteryDevice => ({ name, kind: "other", level });
const names = (devices: BatteryDevice[], entries: string[]) => notInList(devices, entries).map((d) => d.name);

test("an empty list leaves every device", () => {
  expect(names([device("Buds"), device("Mouse")], [])).toEqual(["Buds", "Mouse"]);
  expect(names([device("Buds")], ["", "  "])).toEqual(["Buds"]);
});

test("a device that an entry stands for is left out, as in the widget", () => {
  const devices = [device("Ann's Buds"), device("Mouse")];
  expect(names(devices, ["Ann's Buds"])).toEqual(["Mouse"]);
  expect(names(devices, [" bUDS "])).toEqual(["Mouse"]);
  expect(names(devices, ["Ann's Buds Pro"])).toEqual(["Ann's Buds", "Mouse"]);
});

test("every device has a key of its own, which a level does not change", () => {
  const keys = (level: number) => notInList([device("Pad", level), device("Pad", 9)], []).map((d) => d.key);
  expect(new Set(keys(50)).size).toBe(2);
  expect(keys(50)).toEqual(keys(49));
});
