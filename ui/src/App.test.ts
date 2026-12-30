// @vitest-environment jsdom
import { emit, listen } from "@tauri-apps/api/event";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { StateView, UpdateView } from "./api";
import App from "./App.svelte";

const FOCUS = "perchbar://focus";
const READY = "perchbar://ready";
const AVAILABLE: UpdateView = {
  phase: "available",
  version: "0.5.0",
  percent: null,
  message: null,
};

const scrolled = vi.fn();

beforeEach(() => {
  // jsdom does not lay out, so it has none.
  Element.prototype.scrollIntoView = scrolled;
});

afterEach(() => {
  // The page stops listening when it goes, which needs the mocks.
  cleanup();
  clearMocks();
  scrolled.mockClear();
});

function state(update: UpdateView | null): StateView {
  return {
    widgets: [],
    missingLocal: [],
    instances: [],
    groups: [],
    order: [],
    autostart: true,
    autostartNote: null,
    side: "tray",
    edgeOffset: 0,
    checkUpdates: true,
    autoUpdate: false,
    update,
    version: "0.4.0",
    logFolder: "",
  };
}

/** Mounts the page and waits until it hears focus requests. */
async function mount(view: () => StateView | Promise<StateView>) {
  let ready = false;
  mockIPC(
    (cmd) => {
      if (cmd === "get_state") return view();
    },
    { shouldMockEvents: true },
  );
  await listen(READY, () => (ready = true));
  render(App);
  await waitFor(() => expect(ready).toBe(true));
}

const checkButton = () => screen.findByRole<HTMLButtonElement>("button", { name: "Check for updates" });

test("a request for the update scrolls to it and focuses its first button", async () => {
  await mount(() => state(AVAILABLE));
  const button = await checkButton();
  expect(document.activeElement).not.toBe(button);
  await emit(FOCUS, "@update");
  await waitFor(() => expect(document.activeElement).toBe(button));
  expect(scrolled.mock.contexts).toEqual([screen.getByRole("group", { name: "Updates" })]);
});

test("a request for the update waits for the state", async () => {
  let arrive = (_: StateView) => {};
  const first = new Promise<StateView>((done) => (arrive = done));
  await mount(() => first);
  await emit(FOCUS, "@update");
  arrive(state(AVAILABLE));
  const button = await checkButton();
  await waitFor(() => expect(document.activeElement).toBe(button));
});

test("a request for the update during a check focuses the button after it", async () => {
  let update: UpdateView = { ...AVAILABLE, phase: "checking" };
  await mount(() => state(update));
  const button = await checkButton();
  await emit(FOCUS, "@update");
  await waitFor(() => expect(scrolled).toHaveBeenCalled());
  expect(document.activeElement).toBe(document.body);
  update = AVAILABLE;
  await emit("perchbar://state-changed");
  await waitFor(() => expect(document.activeElement).toBe(button));
});

test("a request for the update does nothing in the Store version", async () => {
  await mount(() => state(null));
  await screen.findByRole("switch", { name: "Start with Windows" });
  await emit(FOCUS, "@update");
  await new Promise((done) => setTimeout(done));
  expect(scrolled).not.toHaveBeenCalled();
  expect(document.activeElement).toBe(document.body);
});
