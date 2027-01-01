// @vitest-environment jsdom
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, test, vi } from "vitest";
import type { AutostartNote, Side, UpdateView } from "../api";
import AppSettings from "./AppSettings.svelte";

afterEach(clearMocks);

type Args = Record<string, unknown>;

const IDLE: UpdateView = {
  phase: "idle",
  version: null,
  notes: null,
  percent: null,
  message: null,
  failed: null,
};

/**
 * Mounts the settings on a fake backend that starts with 8 DIPs of extra
 * space next to the tray. `save` runs before a change is stored; what it
 * throws is the command's error.
 */
async function mount(
  save: (cmd: string, args: Args) => unknown = () => {},
  start: {
    autostart?: boolean;
    autostartNote?: AutostartNote | null;
    showDots?: boolean;
    checkUpdates?: boolean;
    autoUpdate?: boolean;
    update?: UpdateView | null;
  } = {},
) {
  const saved = {
    autostart: true,
    autostartNote: null as AutostartNote | null,
    side: "tray" as Side,
    edgeOffset: 8,
    showDots: true,
    checkUpdates: true,
    autoUpdate: false,
    update: IDLE as UpdateView | null,
    version: "1.2.3",
    ...start,
  };
  const calls: [string, Args][] = [];
  mockIPC(async (cmd, payload) => {
    const args = payload as Args;
    calls.push([cmd, args]);
    await save(cmd, args);
    if (cmd === "set_autostart") saved.autostart = args.on as boolean;
    if (cmd === "set_side") saved.side = args.side as Side;
    if (cmd === "set_edge_offset") saved.edgeOffset = args.dip as number;
    if (cmd === "set_show_dots") saved.showDots = args.on as boolean;
    if (cmd === "set_check_updates") {
      saved.checkUpdates = args.on as boolean;
      saved.autoUpdate &&= saved.checkUpdates;
    }
    if (cmd === "set_auto_update") saved.autoUpdate = args.on as boolean;
  });
  // Like App.svelte: every change reads the state again.
  const onchanged = () => view.rerender({ ...saved });
  const onwhatsnew = vi.fn();
  const view = await render(AppSettings, { ...saved, onchanged, onwhatsnew });
  return {
    onwhatsnew,
    calls,
    saved,
    onchanged,
    autostart: screen.getByRole<HTMLInputElement>("switch", { name: "Start with Windows" }),
    user: userEvent.setup(),
    offset: screen.getByLabelText<HTMLInputElement>("Extra space at the edge"),
    side: screen.getByLabelText<HTMLSelectElement>("Position on the taskbar"),
  };
}

const refuse = (message: string) => () => {
  throw { message };
};

test("shows the saved values", async () => {
  const { offset, side, calls } = await mount();
  expect(offset.value).toBe("8");
  expect(side.value).toBe("tray");
  expect(calls).toEqual([]);
});

test("Enter saves the extra space", async () => {
  const { user, offset, calls } = await mount();
  await user.clear(offset);
  await user.type(offset, "024{Enter}");
  expect(calls).toEqual([["set_edge_offset", { dip: 24 }]]);
  // The saved number, not the typed text.
  await waitFor(() => expect(offset.value).toBe("24"));
  expect(screen.queryByRole("alert")).toBeNull();
});

test("leaving the field saves the extra space", async () => {
  const { user, offset, calls } = await mount();
  await user.clear(offset);
  await user.type(offset, "24");
  expect(calls).toEqual([]);
  await user.tab();
  expect(calls).toEqual([["set_edge_offset", { dip: 24 }]]);
});

test("extra space that is not a number in range shows an error and is not saved", async () => {
  const { user, offset, calls } = await mount();
  await user.clear(offset);
  await user.type(offset, "2001{Enter}");
  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toBe("Use a whole number from 0 to 2000");
  expect(offset.getAttribute("aria-invalid")).toBe("true");
  expect(offset.getAttribute("aria-describedby")).toContain(alert.id);
  expect(offset.value).toBe("2001");
  expect(calls).toEqual([]);
});

test("extra space that cannot be saved shows the error and keeps the text", async () => {
  const { user, offset } = await mount(refuse("Disk full"));
  await user.clear(offset);
  await user.type(offset, "24{Enter}");
  expect((await screen.findByRole("alert")).textContent).toBe("Disk full");
  expect(offset.value).toBe("24");
});

test("typing the saved extra space again clears the error without saving", async () => {
  const { user, offset, calls } = await mount();
  await user.clear(offset);
  await user.type(offset, "x{Enter}");
  await screen.findByRole("alert");
  await user.clear(offset);
  await user.type(offset, " 8 {Enter}");
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
  expect(offset.value).toBe("8");
  expect(offset.getAttribute("aria-invalid")).toBeNull();
  expect(calls).toEqual([]);
});

const dots = () =>
  screen.getByRole<HTMLInputElement>("switch", { name: "Show dots under rotating widgets" });

test("the dots can be turned off and on", async () => {
  const { user, calls } = await mount();
  expect(dots().checked).toBe(true);
  await user.click(dots());
  expect(calls).toEqual([["set_show_dots", { on: false }]]);
  await waitFor(() => expect(dots().checked).toBe(false));
  await user.click(dots());
  expect(calls[1]).toEqual(["set_show_dots", { on: true }]);
  await waitFor(() => expect(dots().checked).toBe(true));
  expect(screen.queryByRole("alert")).toBeNull();
});

test("dots that are off show as off", async () => {
  await mount(undefined, { showDots: false });
  expect(dots().checked).toBe(false);
});

test("dots that cannot be saved show the error under the switch and go back", async () => {
  const { user } = await mount(refuse("Disk full"));
  await user.click(dots());
  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toBe("Disk full");
  expect(inOrder(dots(), alert, daily())).toBe(true);
  await waitFor(() => expect(dots().checked).toBe(true));
});

test("picking a position saves it", async () => {
  const { user, side, calls } = await mount();
  await user.selectOptions(side, "left");
  await waitFor(() => expect(calls).toEqual([["set_side", { side: "left" }]]));
  expect(side.value).toBe("left");
  expect(screen.queryByRole("alert")).toBeNull();
});

test("a position that cannot be saved shows the error and goes back", async () => {
  const { user, side } = await mount(refuse("Disk full"));
  await user.selectOptions(side, "left");
  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toBe("Disk full");
  expect(side.getAttribute("aria-invalid")).toBe("true");
  expect(side.getAttribute("aria-describedby")).toBe(alert.id);
  await waitFor(() => expect(side.value).toBe("tray"));
});

/** A backend whose saves wait until the test ends them, in order. */
function held() {
  const saves: { finish: () => void; fail: (message: string) => void }[] = [];
  const save = () =>
    new Promise<void>((finish, reject) => {
      saves.push({ finish, fail: (message) => reject({ message }) });
    });
  return { saves, save };
}

/** Lets everything that is ready to run finish. */
const settle = () => new Promise((done) => setTimeout(done));

test("the last of two quick picks wins", async () => {
  const { saves, save } = held();
  const { user, side, calls } = await mount(save);
  await user.selectOptions(side, "left");
  await user.selectOptions(side, "tray");
  // The second save waits for the first.
  expect(calls).toEqual([["set_side", { side: "left" }]]);
  saves[0].finish();
  await waitFor(() => expect(calls).toHaveLength(2));
  await settle();
  // The first pick is saved now, but the newer one stays on screen.
  expect(side.value).toBe("tray");
  expect(calls[1]).toEqual(["set_side", { side: "tray" }]);
  saves[1].finish();
  await settle();
  expect(side.value).toBe("tray");
});

test("the error of a pick is not shown while a newer one is waiting", async () => {
  const { saves, save } = held();
  const { user, side, calls } = await mount(save);
  await user.selectOptions(side, "left");
  await user.selectOptions(side, "tray");
  saves[0].fail("Disk full");
  await waitFor(() => expect(calls).toHaveLength(2));
  await settle();
  expect(screen.queryByRole("alert")).toBeNull();
  saves[1].finish();
  await settle();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(side.value).toBe("tray");
});

const OFF_IN_WINDOWS =
  "Windows has this turned off. Turn it on in Settings > Apps > Startup.";
const MANAGED = "This is managed by your organization.";

test("Start with Windows turned off in Windows says where to turn it on", async () => {
  const { autostart } = await mount(undefined, {
    autostart: false,
    autostartNote: "offInWindows",
  });
  const note = screen.getByText(OFF_IN_WINDOWS);
  expect(autostart.checked).toBe(false);
  expect(autostart.disabled).toBe(true);
  expect(autostart.getAttribute("aria-describedby")).toBe(note.id);
});

test.each([true, false])("Start with Windows managed by a policy, on is %s", async (on) => {
  const { autostart } = await mount(undefined, { autostart: on, autostartNote: "managed" });
  const note = screen.getByText(MANAGED);
  expect(autostart.checked).toBe(on);
  expect(autostart.disabled).toBe(true);
  expect(autostart.getAttribute("aria-describedby")).toBe(note.id);
});

test("Start with Windows can be switched when Windows allows it", async () => {
  const { user, autostart, calls } = await mount();
  expect(screen.queryByText(OFF_IN_WINDOWS)).toBeNull();
  expect(screen.queryByText(MANAGED)).toBeNull();
  expect(autostart.hasAttribute("aria-describedby")).toBe(false);
  await user.click(autostart);
  expect(calls).toEqual([["set_autostart", { on: false }]]);
});

test("coming back after turning it on in Windows frees the switch", async () => {
  const { autostart, saved } = await mount(undefined, {
    autostart: false,
    autostartNote: "offInWindows",
  });
  saved.autostart = true;
  saved.autostartNote = null;
  window.dispatchEvent(new Event("focus"));
  await waitFor(() => expect(autostart.disabled).toBe(false));
  expect(autostart.checked).toBe(true);
  expect(screen.queryByText(OFF_IN_WINDOWS)).toBeNull();
});

test("coming back without a note does not read the state again", async () => {
  const { autostart, saved } = await mount();
  saved.autostart = false;
  window.dispatchEvent(new Event("focus"));
  await settle();
  expect(autostart.checked).toBe(true);
});

const LATEST: UpdateView = { ...IDLE, phase: "latest" };
const AVAILABLE: UpdateView = { ...IDLE, phase: "available", version: "0.5.0" };

const daily = () => screen.getByRole<HTMLInputElement>("switch", { name: "Check for updates daily" });
const checkButton = () => screen.getByRole<HTMLButtonElement>("button", { name: "Check for updates" });
/** Whether the button waits for an answer. */
const checking = () => checkButton().getAttribute("aria-disabled") === "true";

test("the Store version shows nothing about updates", async () => {
  await mount(undefined, { update: null });
  expect(screen.queryByRole("group", { name: "Updates" })).toBeNull();
  expect(screen.queryByRole("switch", { name: /update/i })).toBeNull();
  expect(screen.queryByRole("button", { name: /update/i })).toBeNull();
});

test("the daily check can be turned off", async () => {
  const { user, calls } = await mount();
  expect(daily().checked).toBe(true);
  await user.click(daily());
  expect(calls).toEqual([["set_check_updates", { on: false }]]);
  await waitFor(() => expect(daily().checked).toBe(false));
  expect(screen.queryByRole("alert")).toBeNull();
});

test("a daily check that cannot be saved shows the error and goes back", async () => {
  const { user } = await mount(refuse("Cannot save the update setting"));
  await user.click(daily());
  expect((await screen.findByRole("alert")).textContent).toBe("Cannot save the update setting");
  await waitFor(() => expect(daily().checked).toBe(true));
});

const automatic = () =>
  screen.getByRole<HTMLInputElement>("switch", { name: "Install updates automatically" });
const NEEDS_CHECK = "Turn on the daily check to use this.";

test("automatic installing is off until the user turns it on", async () => {
  const { user, calls } = await mount();
  expect(automatic().checked).toBe(false);
  expect(automatic().disabled).toBe(false);
  expect(screen.queryByText(NEEDS_CHECK)).toBeNull();
  await user.click(automatic());
  expect(calls).toEqual([["set_auto_update", { on: true }]]);
  await waitFor(() => expect(automatic().checked).toBe(true));
  await user.click(automatic());
  expect(calls[1]).toEqual(["set_auto_update", { on: false }]);
  await waitFor(() => expect(automatic().checked).toBe(false));
});

test("automatic installing cannot be used without the daily check", async () => {
  const { user, calls } = await mount(undefined, { autoUpdate: true });
  expect(automatic().checked).toBe(true);
  await user.click(daily());
  const note = await screen.findByText(NEEDS_CHECK);
  expect(automatic().disabled).toBe(true);
  expect(automatic().checked).toBe(false);
  expect(automatic().getAttribute("aria-describedby")).toBe(note.id);
  await user.click(automatic());
  expect(calls).toEqual([["set_check_updates", { on: false }]]);

  await user.click(daily());
  await waitFor(() => expect(automatic().disabled).toBe(false));
  expect(automatic().checked).toBe(false);
  expect(screen.queryByText(NEEDS_CHECK)).toBeNull();
});

test("automatic installing that cannot be saved shows the error and goes back", async () => {
  const { user } = await mount(refuse("Cannot save the update setting"));
  await user.click(automatic());
  expect((await screen.findByRole("alert")).textContent).toBe("Cannot save the update setting");
  await waitFor(() => expect(automatic().checked).toBe(false));
});

test("one update setting is saved at a time", async () => {
  const { saves, save } = held();
  const { user, calls } = await mount(save);
  await user.click(automatic());
  await user.click(daily());
  expect(daily().checked).toBe(true);
  expect(calls).toEqual([["set_auto_update", { on: true }]]);
  saves[0].finish();
  await waitFor(() => expect(automatic().getAttribute("aria-busy")).toBe("false"));
  expect(automatic().checked).toBe(true);
});

test("a second click during a check does not check again", async () => {
  const { saves, save } = held();
  const { user, saved, calls } = await mount(save);
  await user.click(checkButton());
  expect(screen.getByText("Checking...").getAttribute("aria-live")).toBe("polite");
  expect(checking()).toBe(true);
  await user.click(checkButton());
  expect(calls).toEqual([["check_for_updates", {}]]);
  saved.update = LATEST;
  saves[0].finish();
  await screen.findByText("You have the latest version.");
  expect(checking()).toBe(false);
});

test("the button keeps the focus during a check", async () => {
  const { saves, save } = held();
  const { user } = await mount(save);
  await user.click(checkButton());
  expect(checking()).toBe(true);
  // Chromium takes the focus from a button that becomes disabled, and a
  // screen reader then talks about the window instead of the check.
  expect(checkButton().disabled).toBe(false);
  expect(document.activeElement).toBe(checkButton());
  saves[0].finish();
  await waitFor(() => expect(checking()).toBe(false));
  expect(document.activeElement).toBe(checkButton());
});

test("a check leaves the focus where the user moved it", async () => {
  const { saves, save } = held();
  const { user, offset } = await mount(save);
  await user.click(checkButton());
  offset.focus();
  saves[0].finish();
  await waitFor(() => expect(checking()).toBe(false));
  expect(document.activeElement).toBe(offset);
});

test("the button cannot be used while the daily check runs", async () => {
  const { saved, onchanged } = await mount(undefined, { update: { ...IDLE, phase: "checking" } });
  expect(checking()).toBe(true);
  saved.update = LATEST;
  await onchanged();
  expect(checking()).toBe(false);
  // The user was not on the button.
  expect(document.activeElement).toBe(document.body);
});

test("a check that is refused shows the error", async () => {
  const { user } = await mount(refuse("Not now"));
  await user.click(checkButton());
  expect((await screen.findByRole("alert")).textContent).toBe("Not now");
  await waitFor(() => expect(checking()).toBe(false));
});

const FAILED: UpdateView = { ...AVAILABLE, phase: "error", message: "The download failed", failed: "install" };

/** The buttons about the update, without What's new beside the version. */
const buttonNames = () =>
  [...screen.getByRole("group", { name: "Updates" }).querySelectorAll("button")]
    .map((b) => b.textContent?.trim())
    .filter((name) => name !== "What's new");

test("a new version offers to install it and its release notes", async () => {
  const { user, calls } = await mount(undefined, { update: AVAILABLE });
  screen.getByText("Version 0.5.0 is available.");
  expect(buttonNames()).toEqual(["Check for updates", "Install", "Release notes"]);
  await user.click(screen.getByRole("button", { name: "Release notes" }));
  await user.click(screen.getByRole("button", { name: "Install" }));
  expect(calls).toEqual([
    ["open_release_notes", {}],
    ["install_update", {}],
  ]);
});

test("a failed install can be tried again", async () => {
  const { user, calls } = await mount(undefined, { update: FAILED });
  screen.getByText("The download failed");
  expect(buttonNames()).toEqual(["Check for updates", "Try again", "Release notes"]);
  await user.click(screen.getByRole("button", { name: "Try again" }));
  expect(calls).toEqual([["install_update", {}]]);
});

test("a known version can still be installed after a failed check", async () => {
  const update: UpdateView = { ...FAILED, message: "No network", failed: "check" };
  const { user, calls } = await mount(undefined, { update });
  expect(screen.getByText("No network").classList.contains("field-error")).toBe(true);
  expect(buttonNames()).toEqual(["Check for updates", "Install", "Release notes"]);
  await user.click(screen.getByRole("button", { name: "Install" }));
  expect(calls).toEqual([["install_update", {}]]);
});

test("nothing else can start while an install runs", async () => {
  const { saves, save } = held();
  const { user, saved, calls, onchanged } = await mount(save, { update: AVAILABLE });
  await user.click(screen.getByRole("button", { name: "Install" }));
  // Before Perchbar says anything: it looks for the newest version first.
  const line = screen.getByText("Checking...");
  expect(buttonNames()).toEqual(["Check for updates"]);
  expect(checking()).toBe(true);

  saved.update = { ...AVAILABLE, phase: "downloading", percent: 41 };
  await onchanged();
  expect(line.textContent?.trim()).toBe("Downloading 0.5.0");
  // Not read out at every percent.
  expect(screen.getByText("41%").closest("[aria-live]")).toBeNull();
  expect(checking()).toBe(true);

  saved.update = { ...AVAILABLE, phase: "installing" };
  await onchanged();
  screen.getByText("Installing 0.5.0. Perchbar restarts by itself.");
  expect(screen.queryByText("41%")).toBeNull();
  expect(checking()).toBe(true);
  expect(calls).toEqual([["install_update", {}]]);

  saved.update = FAILED;
  saves[0].finish();
  await screen.findByText("The download failed");
  expect(checking()).toBe(false);
});

test("the focus is on Try again after a failed install", async () => {
  const { saves, save } = held();
  const { user, saved } = await mount(save, { update: AVAILABLE });
  await user.click(screen.getByRole("button", { name: "Install" }));
  await screen.findByText("Checking...");
  expect(document.activeElement).toBe(document.body);
  saved.update = FAILED;
  saves[0].finish();
  const again = await screen.findByRole("button", { name: "Try again" });
  await waitFor(() => expect(document.activeElement).toBe(again));
});

test("the focus is on the check when there is nothing left to install", async () => {
  const { saves, save } = held();
  const { user, saved } = await mount(save, { update: AVAILABLE });
  await user.click(screen.getByRole("button", { name: "Install" }));
  saved.update = LATEST;
  saves[0].finish();
  await screen.findByText("You have the latest version.");
  await waitFor(() => expect(document.activeElement).toBe(checkButton()));
});

test("an install that is refused shows why", async () => {
  const message = "Updates cannot be installed in a test run";
  const { user } = await mount(refuse(message), { update: AVAILABLE });
  await user.click(screen.getByRole("button", { name: "Install" }));
  expect((await screen.findByRole("alert")).textContent).toBe(message);
  await screen.findByRole("button", { name: "Install" });
});

const notesFor = (version: string) => `## [${version}] - 2027-01-02\n\n### Added\n\n- New.\n`;

const releaseNotes = () => screen.queryByRole("button", { name: "Release notes" });

test("no Release notes button when What's new has the notes of the found version", async () => {
  await mount(undefined, { update: { ...AVAILABLE, notes: notesFor("0.5.0") } });
  expect(releaseNotes()).toBeNull();
  expect(buttonNames()).toEqual(["Check for updates", "Install"]);
});

test("release notes open GitHub when the notes miss that version", async () => {
  const { user, calls, onwhatsnew } = await mount(undefined, {
    update: { ...AVAILABLE, notes: notesFor("0.4.9") },
  });
  await user.click(screen.getByRole("button", { name: "Release notes" }));
  expect(onwhatsnew).not.toHaveBeenCalled();
  expect(calls).toEqual([["open_release_notes", {}]]);
});

test("release notes open GitHub, where the installer is, after a failed install", async () => {
  const { user, calls, onwhatsnew } = await mount(undefined, {
    update: { ...FAILED, notes: notesFor("0.5.0") },
  });
  await user.click(screen.getByRole("button", { name: "Release notes" }));
  expect(onwhatsnew).not.toHaveBeenCalled();
  expect(calls).toEqual([["open_release_notes", {}]]);
});

test("after a failed check the notes that came along are in What's new", async () => {
  await mount(undefined, { update: { ...FAILED, failed: "check", notes: notesFor("0.5.0") } });
  expect(releaseNotes()).toBeNull();
});

test("the Store version has What's new as well", async () => {
  const { user, onwhatsnew } = await mount(undefined, { update: null });
  await user.click(screen.getByRole("button", { name: "What's new" }));
  expect(onwhatsnew).toHaveBeenCalledOnce();
});

test("release notes that do not open show the error", async () => {
  const { user } = await mount(refuse("Cannot open the release notes"), { update: AVAILABLE });
  await user.click(screen.getByRole("button", { name: "Release notes" }));
  expect((await screen.findByRole("alert")).textContent).toBe("Cannot open the release notes");
});

test("a failed check shows why, with one button to check again", async () => {
  const message = "Cannot reach GitHub to check for updates";
  await mount(undefined, { update: { ...IDLE, phase: "error", message } });
  const line = screen.getByText(message);
  expect(line.getAttribute("aria-live")).toBe("polite");
  expect(line.classList.contains("field-error")).toBe(true);
  expect(buttonNames()).toEqual(["Check for updates"]);
  expect(checking()).toBe(false);
});

/** Whether the elements are in the page in this order, which Tab follows. */
const inOrder = (...elements: Element[]) =>
  elements.every(
    (el, i) =>
      i === 0 || !!(elements[i - 1].compareDocumentPosition(el) & Node.DOCUMENT_POSITION_FOLLOWING),
  );

const button = (name: string) => screen.getByRole("button", { name });

/** The controls of the section, by name, in page order. */
const controlNames = () =>
  [...screen.getByRole("region", { name: "Settings" }).querySelectorAll("input, select, button")].map(
    (el) => ((el as HTMLInputElement).labels?.[0] ?? el).textContent?.trim(),
  );

const TASKBAR = [
  "Start with Windows",
  "Position on the taskbar",
  "Extra space at the edge",
  "Show dots under rotating widgets",
];
const BOTTOM = ["Open log folder", "Quit Perchbar"];

test("the taskbar settings come first, then updates, then log folder and Quit", async () => {
  await mount(undefined, { checkUpdates: false, update: AVAILABLE });
  expect(controlNames()).toEqual([
    ...TASKBAR,
    "What's new",
    "Check for updates",
    "Install",
    "Release notes",
    "Check for updates daily",
    "Install updates automatically",
    ...BOTTOM,
  ]);
  expect(
    inOrder(
      screen.getByLabelText("Extra space at the edge"),
      screen.getByText("Version 1.2.3"),
      screen.getByText("Version 0.5.0 is available."),
      checkButton(),
    ),
  ).toBe(true);
  expect(inOrder(automatic(), screen.getByText(NEEDS_CHECK), button("Open log folder"))).toBe(true);
});

test("without updates, the version sits between the taskbar settings and the bottom", async () => {
  await mount(undefined, { update: null });
  expect(controlNames()).toEqual([...TASKBAR, "What's new", ...BOTTOM]);
});

test.each(BOTTOM)("an error of %s shows below those buttons", async (name) => {
  const { user } = await mount(refuse("No luck"));
  await user.click(button(name));
  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toBe("No luck");
  expect(inOrder(button("Quit Perchbar"), alert)).toBe(true);
});

test("an error of Start with Windows stays with its switch, apart from the bottom", async () => {
  const { user, autostart, side } = await mount(refuse("No luck"));
  await user.click(autostart);
  const alert = await screen.findByRole("alert");
  expect(screen.getByRole("group", { name: "General" }).contains(alert)).toBe(true);
  expect(inOrder(autostart, alert, side)).toBe(true);
});

test("a refused check shows why below its button, which stays where it was", async () => {
  const { user } = await mount(refuse("Not now"));
  await user.click(checkButton());
  expect(inOrder(checkButton(), await screen.findByRole("alert"), daily())).toBe(true);
});

test.each([
  ["Check for updates daily", daily, () => automatic()],
  ["Install updates automatically", () => automatic(), () => button("Open log folder")],
])("why %s cannot be saved shows under it", async (_, box, next) => {
  const { user } = await mount(refuse("Disk full"));
  await user.click(box());
  const alert = await screen.findByRole("alert");
  expect(inOrder(box(), alert, next())).toBe(true);
  expect(box().getAttribute("aria-describedby")).toBe(alert.id);
});

test("the settings are in groups, named where the section's name is not enough", async () => {
  await mount();
  const group = (name: string) => screen.getByRole("group", { name });
  expect(group("General").contains(screen.getByLabelText("Extra space at the edge"))).toBe(true);
  expect(group("Updates").contains(screen.getByText("Version 1.2.3"))).toBe(true);
  expect(group("Updates").contains(automatic())).toBe(true);
  // The card with the two buttons has no name of its own: the section's is enough.
  expect(screen.getAllByRole("group")).toHaveLength(2);
});

test("every button has the same style, and only installing stands out", async () => {
  await mount(undefined, { update: AVAILABLE });
  const buttons = [...screen.getByRole("region", { name: "Settings" }).querySelectorAll("button")];
  expect(buttons.filter((b) => !b.classList.contains("btn"))).toEqual([]);
  expect(buttons.filter((b) => b.classList.contains("subtle"))).toEqual([]);
  expect(buttons.filter((b) => b.classList.contains("accent"))).toEqual([button("Install")]);
});

test("a new version is not told in the quiet grey", async () => {
  const { saved, onchanged } = await mount(undefined, { update: AVAILABLE });
  expect(screen.getByText("Version 0.5.0 is available.").classList.contains("muted")).toBe(false);
  saved.update = LATEST;
  await onchanged();
  expect(screen.getByText("You have the latest version.").classList.contains("muted")).toBe(true);
});

test.each([
  ["downloading", "Downloading 0.5.0"],
  ["installing", "Installing 0.5.0. Perchbar restarts by itself."],
] as const)("while %s the status is not told in the quiet grey", async (phase, text) => {
  await mount(undefined, { update: { ...AVAILABLE, phase } });
  expect(screen.getByText(text).classList.contains("muted")).toBe(false);
});
