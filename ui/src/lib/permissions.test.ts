import { expect, test } from "vitest";
import { permissionLines, replaceNotice, reviewIntro } from "./permissions";

const MEDIA = "This widget can see what is playing on this PC, and control it when you click its buttons.";
const SENDS = "It could send what you play to these websites.";
const BATTERY = "This widget can see the names and battery levels of your connected Bluetooth devices.";
const LOAD =
  "This widget can see how busy this PC is: processor, memory, graphics, disk and network speed, and the temperature of the graphics. It cannot see which programs or websites.";
const asks = (network: string[], media = false, battery = false, load = false) => ({ network, media, battery, load });

test("empty permissions say so", () =>
  expect(permissionLines(asks([]))).toEqual([{ lead: "No network, file or data access", items: [] }]));

test("websites are listed in order", () =>
  expect(permissionLines(asks(["a.com", "b.com"]))).toEqual([
    { lead: "This widget will contact:", items: ["a.com", "b.com"] },
  ]));

test("media has its own line", () =>
  expect(permissionLines(asks([], true))).toEqual([{ lead: MEDIA, items: [] }]));

test("media and websites together get a warning", () =>
  expect(permissionLines(asks(["a.com"], true))).toEqual([
    { lead: "This widget will contact:", items: ["a.com"] },
    { lead: MEDIA, items: [] },
    { lead: SENDS, items: [] },
  ]));

test("a new website of a widget that already sees media gets the warning too", () =>
  expect(permissionLines(asks(["b.com"]), asks(["a.com", "b.com"], true))).toEqual([
    { lead: "This widget will contact:", items: ["b.com"] },
    { lead: SENDS, items: [] },
  ]));

test("media for a widget with approved websites names them all", () => {
  const all = asks(["a.com", "b.com"], true);
  const sends = { lead: "It could send what you play to:", items: ["a.com", "b.com"] };
  expect(permissionLines(asks([], true), all)).toEqual([{ lead: MEDIA, items: [] }, sends]);
  // "These websites" would leave out the one from before.
  expect(permissionLines(asks(["b.com"], true), all)).toEqual([
    { lead: "This widget will contact:", items: ["b.com"] },
    { lead: MEDIA, items: [] },
    sends,
  ]);
});

test("the battery of devices has its own line", () =>
  expect(permissionLines(asks([], false, true))).toEqual([{ lead: BATTERY, items: [] }]));

test("the battery of devices and websites together get a warning", () => {
  const sends = "It could send the names and battery levels of your devices to";
  expect(permissionLines(asks(["a.com"], false, true))).toEqual([
    { lead: "This widget will contact:", items: ["a.com"] },
    { lead: BATTERY, items: [] },
    { lead: `${sends} these websites.`, items: [] },
  ]);
  const all = asks(["a.com"], false, true);
  expect(permissionLines(asks([], false, true), all)).toEqual([
    { lead: BATTERY, items: [] },
    { lead: `${sends}:`, items: ["a.com"] },
  ]);
  expect(permissionLines(asks(["a.com"]), all)).toEqual([
    { lead: "This widget will contact:", items: ["a.com"] },
    { lead: `${sends} these websites.`, items: [] },
  ]);
});

test("how busy the PC is has its own line", () => {
  expect(permissionLines(asks([], false, false, true))).toEqual([{ lead: LOAD, items: [] }]);
  expect(permissionLines(asks([], false, false, true), asks(["a.com"], false, true, true))).toEqual([
    { lead: LOAD, items: [] },
    { lead: "It could send the names and battery levels of your devices and how busy this PC is to:", items: ["a.com"] },
  ]);
});

test("one warning names both what you play and your devices", () =>
  expect(permissionLines(asks([], false, true), asks(["a.com"], true, true))).toEqual([
    { lead: BATTERY, items: [] },
    { lead: "It could send what you play and the names and battery levels of your devices to:", items: ["a.com"] },
  ]));

test("a first review has no 'more than you allowed' intro", () => {
  expect(reviewIntro("My Clock", true)).toBeUndefined();
  expect(reviewIntro("My Clock", false)).toMatch(/^My Clock now asks for more than you allowed/);
});

test("replacing a missing widget says what carries over", () => {
  expect(replaceNotice("my-clock", { folder: "C:/old", bundled: null, instances: 2, secrets: true })).toBe(
    "This replaces my-clock, whose folder is missing (C:/old). Its 2 copies keep their settings. The new widget also gets the saved API keys that it has a setting for.",
  );
  expect(replaceNotice("my-clock", { folder: "C:/old", bundled: null, instances: 1, secrets: false })).toBe(
    "This replaces my-clock, whose folder is missing (C:/old). Its 1 copy keeps its settings.",
  );
  expect(replaceNotice("my-clock", { folder: "C:/old", bundled: null, instances: 0, secrets: false })).toBe(
    "This replaces my-clock, whose folder is missing (C:/old).",
  );
});

test("taking over widgets left from an earlier install says so", () => {
  expect(replaceNotice("my-clock", { folder: null, bundled: null, instances: 2, secrets: true })).toBe(
    "Perchbar still has 2 copies of an earlier my-clock. This folder takes them over, and they keep their settings. The new widget also gets the saved API keys that it has a setting for.",
  );
  expect(replaceNotice("my-clock", { folder: null, bundled: null, instances: 1, secrets: false })).toBe(
    "Perchbar still has 1 copy of an earlier my-clock. This folder takes it over, and it keeps its settings.",
  );
});

test("taking the place of a widget of Perchbar says so, and how to get it back", () => {
  const over = { folder: null, bundled: "World Clock", secrets: false };
  expect(replaceNotice("world-clock", { ...over, instances: 0 })).toBe(
    "This takes the place of World Clock of Perchbar. Remove widget on its page brings that one back.",
  );
  expect(replaceNotice("world-clock", { ...over, instances: 1 })).toBe(
    "This takes the place of World Clock of Perchbar. 1 copy keeps its settings. Remove widget on its page removes it and brings the one of Perchbar back.",
  );
  expect(replaceNotice("world-clock", { ...over, instances: 2, secrets: true })).toMatch(
    /2 copies keep their settings, but their saved API keys are deleted\. Remove widget on its page removes them and brings the one of Perchbar back, without the keys\.$/,
  );
  expect(replaceNotice("world-clock", { ...over, instances: 1, secrets: true })).toMatch(
    /1 copy keeps its settings, but its saved API keys are deleted\./,
  );
});
