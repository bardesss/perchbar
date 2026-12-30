import { expect, test } from "vitest";
import type { UpdateView } from "../api";
import { updateLine } from "./update";

const none: UpdateView = {
  phase: "idle",
  version: null,
  notes: null,
  percent: null,
  message: null,
  failed: null,
};
const found = { ...none, version: "0.5.0" };

test.each<[string, UpdateView, string, string[], string?]>([
  ["idle", none, "", []],
  ["checking", { ...none, phase: "checking" }, "Checking...", []],
  ["checking again", { ...found, phase: "checking" }, "Checking...", []],
  ["latest", { ...none, phase: "latest" }, "You have the latest version.", []],
  ["available", { ...found, phase: "available" }, "Version 0.5.0 is available.", ["install", "notes"]],
  ["downloading", { ...found, phase: "downloading", percent: 42 }, "Downloading 0.5.0", [], "42%"],
  ["downloading, size unknown", { ...found, phase: "downloading" }, "Downloading 0.5.0", []],
  [
    "installing",
    { ...found, phase: "installing" },
    "Installing 0.5.0. Perchbar restarts by itself.",
    [],
  ],
  ["error", { ...none, phase: "error", message: "No network" }, "No network", []],
  [
    "a failed check with a version",
    { ...found, phase: "error", message: "No network", failed: "check" },
    "No network",
    ["install", "notes"],
  ],
  [
    "a failed install",
    { ...found, phase: "error", message: "The download failed", failed: "install" },
    "The download failed",
    ["retry", "notes"],
  ],
])("%s", (_, view, text, actions, progress) => {
  expect(updateLine(view)).toEqual({ text, actions, progress });
});
