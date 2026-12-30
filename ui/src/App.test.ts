// @vitest-environment jsdom
import { emit, listen } from "@tauri-apps/api/event";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { InstanceView, StateView, UpdateView, WidgetView } from "./api";
import App from "./App.svelte";

const FOCUS = "perchbar://focus";
const READY = "perchbar://ready";
const AVAILABLE: UpdateView = {
  phase: "available",
  version: "0.5.0",
  notes: null,
  percent: null,
  message: null,
  failed: null,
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
      if (cmd === "get_logs") return [];
      if (cmd === "add_instance") return "c";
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

const nothing = { network: [], files: [], sources: [] };

function withWidgets(ids: string[], update: UpdateView | null = null): StateView {
  const widget: WidgetView = {
    id: "clock",
    name: "Clock",
    description: "",
    author: "",
    version: "1.0.0",
    settings: [],
    permissions: nothing,
    added: nothing,
    firstReview: false,
    local: false,
    blocked: null,
    folder: null,
  };
  const instance = (id: string): InstanceView => ({
    id,
    widget: "clock",
    settings: {},
    secretsSet: [],
    secretsUnreadable: false,
    hidden: false,
    maxWidth: null,
    status: { state: "ok", text: null, message: null },
  });
  return { ...state(update), widgets: [widget], instances: ids.map(instance), order: ids };
}

const title = () => screen.queryByRole("heading", { level: 2, name: "What's new" });
const editor = (name: string) => screen.queryByRole("heading", { level: 2, name });
const current = () => document.querySelector("[aria-current]")?.textContent?.trim();
const row = (name: RegExp) => screen.findByRole("button", { name });

async function openNews(ids: string[] = ["a", "b"]) {
  // As outside the Store: there is always something about updates.
  const saved = { view: withWidgets(ids, { ...AVAILABLE, phase: "idle", version: null }) };
  await mount(() => saved.view);
  const user = userEvent.setup();
  await user.click(await row(/^What's new$/));
  expect(title()).toBeTruthy();
  return { user, saved };
}

test("What's new opens in place of the widget and closes for one", async () => {
  await mount(() => withWidgets(["a", "b"]));
  const user = userEvent.setup();
  await waitFor(() => expect(current()).toContain("Clock"));
  await user.click(await row(/^What's new$/));
  expect(document.activeElement).toBe(title());
  expect(current()).toBeUndefined();
  // The one that was selected before.
  await user.click(await row(/^Clock(?! 2)/));
  expect(title()).toBeNull();
  expect(editor("Clock")).toBeTruthy();
  expect(current()).toBe("Clock");
});

test("What's new works without widgets", async () => {
  await openNews([]);
  expect(screen.getByRole("main").textContent).not.toContain("Nothing on your taskbar yet.");
});

test("a request opens What's new, also before the state is there", async () => {
  let arrive = (_: StateView) => {};
  const first = new Promise<StateView>((done) => (arrive = done));
  await mount(() => first);
  await emit(FOCUS, "@whats-new");
  arrive(withWidgets(["a"]));
  await waitFor(() => expect(title()).toBeTruthy());
});

test.each(["a", "@update"])("a request for %s closes What's new", async (id) => {
  await openNews();
  await emit(FOCUS, id);
  await waitFor(() => expect(title()).toBeNull());
});

test("adding a widget closes What's new", async () => {
  const { user, saved } = await openNews(["a"]);
  // jsdom has no modal dialogs.
  HTMLDialogElement.prototype.showModal = function () {
    this.open = true;
  };
  HTMLDialogElement.prototype.close = function () {
    this.open = false;
  };
  await user.click(await row(/^Add widget$/));
  saved.view = withWidgets(["a", "c"]);
  const dialog = await screen.findByRole("dialog");
  await user.click(dialog.querySelector<HTMLElement>("button.pick")!);
  await waitFor(() => expect(title()).toBeNull());
  await waitFor(() => expect(editor("Clock 2")).toBeTruthy());
});

test("What's new stays open when the selected widget goes", async () => {
  const { saved } = await openNews();
  saved.view = withWidgets(["b"]);
  await emit("perchbar://state-changed");
  await waitFor(() => expect(screen.queryByRole("button", { name: /^Clock 2/ })).toBeNull());
  expect(title()).toBeTruthy();
});

test("a version found while What's new is open appears in it", async () => {
  const { saved } = await openNews();
  const button = await row(/^What's new$/);
  button.focus();
  const notes = "## [0.5.0] - 2027-01-02\n\n### Added\n\n- Brand new.\n";
  saved.view = withWidgets(["a", "b"], { ...AVAILABLE, notes });
  await emit("perchbar://state-changed");
  await screen.findByText("Brand new.");
  expect(screen.getAllByRole("heading", { level: 3 })[0].textContent).toBe("0.5.0");
  expect(document.activeElement).toBe(button);
});

test("a widget opened from What's new starts at its top", async () => {
  const { user } = await openNews();
  const main = screen.getByRole("main");
  main.scrollTop = 200;
  await user.click(await row(/^Clock 2/));
  await waitFor(() => expect(main.scrollTop).toBe(0));
});

test("What's new that comes back after a failed read leaves the focus alone", async () => {
  let fail = false;
  await mount(() => {
    if (fail) throw { message: "No state" };
    return withWidgets(["a"]);
  });
  const user = userEvent.setup();
  await user.click(await row(/^What's new$/));
  const field = screen.getByLabelText("Extra space at the edge");
  field.focus();
  fail = true;
  await emit("perchbar://state-changed");
  await screen.findByText("No state");
  fail = false;
  await emit("perchbar://state-changed");
  await waitFor(() => expect(title()).toBeTruthy());
  expect(document.activeElement).toBe(field);
});

test("What's new gets the focus each time it is opened", async () => {
  const { user } = await openNews();
  await user.click(await row(/^Clock 2/));
  await user.click(await row(/^What's new$/));
  expect(document.activeElement).toBe(title());
  await user.click(await row(/^What's new$/));
  expect(document.activeElement).toBe(title());
});
