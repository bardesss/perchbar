// @vitest-environment jsdom
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, test } from "vitest";
import type { AutostartNote, Side } from "../api";
import AppSettings from "./AppSettings.svelte";

afterEach(clearMocks);

type Args = Record<string, unknown>;

/**
 * Mounts the settings on a fake backend that starts with 8 DIPs of extra
 * space next to the tray. `save` runs before a change is stored; what it
 * throws is the command's error.
 */
async function mount(
  save: (cmd: string, args: Args) => unknown = () => {},
  start: { autostart?: boolean; autostartNote?: AutostartNote | null } = {},
) {
  const saved = {
    autostart: true,
    autostartNote: null as AutostartNote | null,
    side: "tray" as Side,
    edgeOffset: 8,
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
  });
  // Like App.svelte: every change reads the state again.
  const onchanged = () => view.rerender({ ...saved });
  const view = await render(AppSettings, { ...saved, onchanged });
  return {
    calls,
    saved,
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
