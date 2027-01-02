// @vitest-environment jsdom
import { emit, listen } from "@tauri-apps/api/event";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { BatteryDevices, FolderReport, InstanceView, StateView, UpdateView, WidgetView } from "./api";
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
  // jsdom has no modal dialogs.
  HTMLDialogElement.prototype.showModal = function () {
    this.open = true;
  };
  HTMLDialogElement.prototype.close = function () {
    this.open = false;
    this.dispatchEvent(new Event("close"));
  };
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
    localUnreadable: null,
    instances: [],
    groups: [],
    order: [],
    autostart: true,
    autostartNote: null,
    side: "tray",
    edgeOffset: 0,
    showDots: true,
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

const gear = () => screen.getByRole("button", { name: /^Settings/ });
const startSwitch = () => screen.queryByRole("switch", { name: "Start with Windows" });

const checkButton = () => screen.findByRole<HTMLButtonElement>("button", { name: "Check for updates" });

test("a request for the update scrolls to it and focuses its first button", async () => {
  await mount(() => state(AVAILABLE));
  const user = userEvent.setup();
  await user.click(gear());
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

test("a request for the update during a check focuses the button", async () => {
  let update: UpdateView = { ...AVAILABLE, phase: "checking" };
  await mount(() => state(update));
  await emit(FOCUS, "@update");
  const button = await checkButton();
  await waitFor(() => expect(scrolled).toHaveBeenCalled());
  await waitFor(() => expect(document.activeElement).toBe(button));
  update = AVAILABLE;
  await emit("perchbar://state-changed");
  await screen.findByText("Version 0.5.0 is available.");
  expect(document.activeElement).toBe(button);
});

test("a request for the update opens only the settings in the Store version", async () => {
  await mount(() => state(null));
  await emit(FOCUS, "@update");
  await waitFor(() => expect(startSwitch()).toBeTruthy());
  await new Promise((done) => setTimeout(done));
  expect(scrolled).not.toHaveBeenCalled();
  expect(document.activeElement).toBe(document.body);
});

test("the gear opens the settings", async () => {
  await mount(() => state(AVAILABLE));
  const user = userEvent.setup();
  expect(startSwitch()).toBeNull();
  expect(gear().getAttribute("aria-current")).toBeNull();
  await user.click(gear());
  expect(startSwitch()).toBeTruthy();
  expect(gear().getAttribute("aria-current")).toBe("true");
});

test("the gear says when there is a new version", async () => {
  let update: UpdateView = { ...AVAILABLE, phase: "idle", version: null };
  await mount(() => state(update));
  await screen.findByRole("button", { name: "Settings" });
  update = AVAILABLE;
  await emit("perchbar://state-changed");
  await screen.findByRole("button", { name: "Settings, new version available" });
});

test("with nothing on the taskbar the page says where to start", async () => {
  await mount(() => state(AVAILABLE));
  await screen.findByText("Switch on a widget on the left to put it on your taskbar.");
});

const nothing = { network: [], media: false, battery: false, load: false };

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
    bundled: null,
    afterRemove: null,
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
  await user.click(gear());
  await user.click(await row(/^What's new$/));
  expect(title()).toBeTruthy();
  return { user, saved };
}

test("a widget that hides itself says why and keeps its page and switch", async () => {
  const view = withWidgets(["a"]);
  view.instances[0].status = { state: "hiding", text: null, message: "Nothing is playing" };
  await mount(() => view);
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Clock Hidden: Nothing is playing" }));
  const page = within(screen.getByRole("article", { name: "Clock" }));
  const line = page.getByText("Hidden: Nothing is playing");
  expect(line.classList.contains("error")).toBe(false);
  for (const box of screen.getAllByRole<HTMLInputElement>("switch", { name: /taskbar/ })) {
    expect(box.checked).toBe(true);
  }
});

test("What's new opens in place of the widget and closes for one", async () => {
  await mount(() => withWidgets(["a", "b"]));
  const user = userEvent.setup();
  await waitFor(() => expect(current()).toContain("Clock"));
  await user.click(gear());
  await user.click(await row(/^What's new$/));
  expect(document.activeElement).toBe(title());
  expect(current()).toBe("Settings");
  // The one that was selected before.
  await user.click(await row(/^Clock(?! 2)/));
  expect(title()).toBeNull();
  expect(editor("Clock")).toBeTruthy();
  expect(current()).toBe("Clock");
});

test("What's new works without widgets", async () => {
  await openNews([]);
  expect(screen.getByRole("main").textContent).not.toContain("Switch on a widget");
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
  const { user } = await backend(neverAdded());
  await emit(FOCUS, "@whats-new");
  await waitFor(() => expect(title()).toBeTruthy());
  await user.click(rowSwitch());
  await waitFor(() => expect(editor("Clock")).toBeTruthy());
  expect(title()).toBeNull();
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
  const button = gear();
  button.focus();
  const notes = "## [99.0.0] - 2027-01-02\n\n### Added\n\n- Brand new.\n";
  saved.view = withWidgets(["a", "b"], { ...AVAILABLE, version: "99.0.0", notes });
  await emit("perchbar://state-changed");
  await screen.findByText("Brand new.");
  expect(screen.getAllByRole("heading", { level: 3 })[0].textContent).toBe("99.0.0");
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
  await user.click(gear());
  await user.click(await row(/^What's new$/));
  const field = gear();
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
  await user.click(gear());
  await user.click(await row(/^What's new$/));
  expect(document.activeElement).toBe(title());
  gear().focus();
  await emit(FOCUS, "@whats-new");
  await waitFor(() => expect(document.activeElement).toBe(title()));
});

test("Back goes from What's new to its button in the settings", async () => {
  const { user } = await openNews();
  await user.click(await row(/^Back$/));
  expect(title()).toBeNull();
  expect(startSwitch()).toBeTruthy();
  await waitFor(() => expect(document.activeElement).toBe(screen.getByRole("button", { name: "What's new" })));
});

test("a request for the update opens the settings at the update", async () => {
  await mount(() => withWidgets(["a"], AVAILABLE));
  await waitFor(() => expect(editor("Clock")).toBeTruthy());
  await emit(FOCUS, "@update");
  const button = await checkButton();
  await waitFor(() => expect(document.activeElement).toBe(button));
  expect(editor("Clock")).toBeNull();
});

test("a failed read keeps what is typed in the settings", async () => {
  let fail = false;
  await mount(() => {
    if (fail) throw { message: "No state" };
    return withWidgets(["a"]);
  });
  const user = userEvent.setup();
  await user.click(gear());
  const field = screen.getByLabelText<HTMLInputElement>("Extra space at the edge");
  await user.clear(field);
  await user.type(field, "24");
  fail = true;
  await emit("perchbar://state-changed");
  await screen.findByText("No state");
  expect(document.activeElement).toBe(field);
  expect(field.value).toBe("24");
});

type Args = Record<string, unknown>;

const REPORT: FolderReport = {
  folder: "C:\\mine",
  id: "mine",
  name: "Mine",
  version: "1.0.0",
  author: "Ann",
  description: "",
  permissions: { network: ["example.com"], media: false, battery: false, load: false },
  replaces: null,
  errors: [],
};

const REVIEW = "Waiting for permission review";

/**
 * A fake backend with real answers for what the lists do. `fail` makes the
 * named command refuse; `calls` has every command but the reads.
 */
async function backend(start: StateView, seen?: { now: BatteryDevices | null; asked: number }) {
  const saved = { view: start, fail: null as string | null, calls: [] as [string, Args][], picked: null as string | null, report: REPORT, gate: null as Promise<void> | null, slow: "", finish: () => {} };
  let ready = false;
  mockIPC(
    async (cmd, payload) => {
      if (cmd === "get_state") return structuredClone(saved.view);
      if (cmd === "get_logs") return [];
      if (cmd === "get_battery_devices" && seen) {
        seen.asked++;
        if (!seen.now) throw { message: "Not now" };
        return structuredClone(seen.now);
      }
      if (cmd === "plugin:dialog|open") {
        saved.calls.push([cmd, {}]);
        if (cmd === saved.fail) throw new Error("no picker");
        return saved.picked;
      }
      const args = payload as Args;
      saved.calls.push([cmd, args]);
      if (cmd === saved.slow) return new Promise<void>((done) => (saved.finish = done));
      if (saved.gate) await saved.gate;
      if (cmd === saved.fail) throw { message: "Disk full" };
      const view = saved.view;
      if (cmd === "set_hidden") {
        const inst = view.instances.find((i) => i.id === args.id)!;
        const returns = inst.hidden && !args.hidden;
        inst.hidden = args.hidden as boolean;
        if (returns) view.order = [...view.order.filter((o) => o !== inst.id), inst.id];
        // As `normalize` in instances.rs: hidden is never in a group.
        for (const g of view.groups) {
          if (!inst.hidden || !g.members.includes(inst.id)) continue;
          g.members = g.members.filter((m) => m !== inst.id);
          view.order.push(inst.id);
        }
      }
      if (cmd === "add_instance") {
        const made = withWidgets(["new"]).instances[0];
        view.instances.push({ ...made, widget: args.widget as string });
        view.order.push("new");
        return "new";
      }
      if (cmd === "remove_instance") {
        view.instances = view.instances.filter((i) => i.id !== args.id);
        view.order = view.order.filter((o) => o !== args.id);
      }
      if (cmd === "update_settings") {
        const inst = view.instances.find((i) => i.id === args.id)!;
        inst.settings = args.settings as InstanceView["settings"];
      }
      if (cmd === "remove_widget") {
        view.missingLocal = view.missingLocal.filter((m) => m.id !== args.id);
      }
      if (cmd === "inspect_folder") return saved.report;
      if (cmd === "install_local") {
        const made = withWidgets([]).widgets[0];
        view.widgets.push({ ...made, id: "mine", name: "Mine", local: true });
        return "mine";
      }
      if (cmd === "approve_permissions") {
        const widget = view.widgets.find((w) => w.id === args.id)!;
        widget.blocked = null;
      }
    },
    { shouldMockEvents: true },
  );
  await listen(READY, () => (ready = true));
  render(App);
  await waitFor(() => expect(ready).toBe(true));
  await screen.findByRole("heading", { name: "Available widgets" });
  return { saved, user: userEvent.setup() };
}

const available = () => within(screen.getByRole("list", { name: "Available widgets" }));
const onTaskbar = () => within(screen.getByRole("list", { name: "On your taskbar" }));
const CLOCK = "Show Clock on the taskbar";
/** The switch of a row, in whichever list it is. */
const rowSwitch = (name = CLOCK) => screen.getByRole<HTMLInputElement>("switch", { name });

/** Clock and Weather are on; nothing else is installed. */
function twoWidgets(): StateView {
  const view = withWidgets(["a", "b"]);
  view.widgets.push({ ...view.widgets[0], id: "weather", name: "Weather", description: "Rain or not" });
  view.instances[1].widget = "weather";
  return view;
}

/** Clock is installed, but there is no copy of it. */
function neverAdded(part: Partial<WidgetView> = {}): StateView {
  const view = withWidgets([]);
  Object.assign(view.widgets[0], part);
  return view;
}

test("switching off moves a widget to the available ones", async () => {
  const start = twoWidgets();
  start.instances.push({ ...start.instances[1], id: "off", hidden: true });
  const { user } = await backend(start);
  expect(available().queryByRole("switch", { name: CLOCK })).toBeNull();
  await user.click(onTaskbar().getByRole("switch", { name: CLOCK }));
  await waitFor(() => expect(available().getByRole("switch", { name: CLOCK })).toBeTruthy());
  expect(onTaskbar().queryByRole("switch", { name: CLOCK })).toBeNull();
  await waitFor(() => expect(document.activeElement).toBe(rowSwitch()));
  expect(rowSwitch().checked).toBe(false);
  expect(editor("Clock")).toBeTruthy();
});

test("switching on moves a widget to the taskbar and opens it", async () => {
  const start = twoWidgets();
  start.instances[0].hidden = true;
  const { user } = await backend(start);
  await waitFor(() => expect(editor("Weather")).toBeTruthy());
  await user.click(available().getByRole("switch", { name: CLOCK }));
  await waitFor(() => expect(onTaskbar().getByRole("switch", { name: CLOCK })).toBeTruthy());
  await waitFor(() => expect(document.activeElement).toBe(rowSwitch()));
  expect(editor("Clock")).toBeTruthy();
});

test("a switch that cannot be saved goes back and says why", async () => {
  const { user, saved } = await backend(withWidgets(["a"]));
  saved.fail = "set_hidden";
  await user.click(rowSwitch());
  expect((await screen.findByRole("alert")).textContent).toBe("Disk full");
  await waitFor(() => expect(rowSwitch().checked).toBe(true));
});

test("switching on a widget without copies adds it", async () => {
  const { user, saved } = await backend(neverAdded());
  await user.click(rowSwitch());
  await waitFor(() => expect(editor("Clock")).toBeTruthy());
  expect(saved.calls).toEqual([["add_instance", { widget: "clock" }]]);
  expect(onTaskbar().getByRole("switch", { name: CLOCK })).toBeTruthy();
  await waitFor(() => expect(document.activeElement).toBe(rowSwitch()));
});

test("two quick clicks add one copy", async () => {
  const { user, saved } = await backend(neverAdded());
  const box = rowSwitch();
  box.click();
  box.click();
  await waitFor(() => expect(editor("Clock")).toBeTruthy());
  await user.click(gear());
  expect(saved.calls).toHaveLength(1);
});

test("a widget without copies has a page that can add it", async () => {
  const { user, saved } = await backend(neverAdded({ description: "The time", author: "Ann" }));
  await user.click(available().getByRole("button", { name: /Clock/ }));
  const main = within(screen.getByRole("main"));
  expect(main.getByText("The time")).toBeTruthy();
  expect(main.getByText("By Ann, version 1.0.0")).toBeTruthy();
  await user.click(main.getByRole("switch", { name: "Show on the taskbar" }));
  await waitFor(() => expect(saved.calls).toEqual([["add_instance", { widget: "clock" }]]));
  const now = await main.findByRole<HTMLInputElement>("switch", { name: "Show on the taskbar", checked: true });
  await waitFor(() => expect(document.activeElement).toBe(now));
});

test("a widget that waits for approval cannot be switched on", async () => {
  const { user, saved } = await backend(neverAdded({ blocked: REVIEW, firstReview: true }));
  expect(rowSwitch().disabled).toBe(true);
  await user.click(available().getByRole("button", { name: new RegExp(REVIEW) }));
  const main = within(screen.getByRole("main"));
  expect(main.getByRole<HTMLInputElement>("switch").disabled).toBe(true);
  await user.click(main.getByRole("button", { name: "Allow" }));
  await waitFor(() => expect(rowSwitch().disabled).toBe(false));
  expect(saved.calls.map(([cmd]) => cmd)).toEqual(["approve_permissions"]);
});

test("a widget that wants to see what is playing says so before Allow", async () => {
  const start = withWidgets(["a"]);
  const asked = { network: ["example.com"], media: true, battery: false, load: false };
  Object.assign(start.widgets[0], { blocked: REVIEW, permissions: asked, added: { network: [], media: true, battery: false, load: false } });
  const { user, saved } = await backend(start);
  await waitFor(() => expect(editor("Clock")).toBeTruthy());
  const review = within(screen.getByRole("region", { name: "Permissions" }));
  expect(review.getByText(/^This widget can see what is playing on this PC/)).toBeTruthy();
  expect(review.getByText("It could send what you play to:")).toBeTruthy();
  expect(review.getByText("example.com")).toBeTruthy();
  await user.click(review.getByRole("button", { name: "Allow" }));
  await waitFor(() => expect(saved.calls).toEqual([["approve_permissions", { id: "clock", permissions: asked }]]));
});

test("a copy that is off says that its widget waits for approval", async () => {
  const start = withWidgets(["a"]);
  start.instances[0].hidden = true;
  start.widgets[0].blocked = REVIEW;
  await backend(start);
  expect(available().getByText(REVIEW)).toBeTruthy();
});

test("Add another adds a second copy", async () => {
  const { user, saved } = await backend(withWidgets(["a"]));
  await user.click(await row(/^Add another$/));
  await waitFor(() => expect(editor("Clock 2")).toBeTruthy());
  expect(saved.calls).toEqual([["add_instance", { widget: "clock" }]]);
});

test("the switch on the page of a widget keeps the page and the focus", async () => {
  const { user } = await backend(withWidgets(["a"]));
  const box = await screen.findByRole<HTMLInputElement>("switch", { name: "Show on the taskbar" });
  await user.click(box);
  await waitFor(() => expect(available().getByRole("switch", { name: CLOCK })).toBeTruthy());
  expect(editor("Clock")).toBeTruthy();
  expect(document.activeElement).toBe(box);
  expect(box.checked).toBe(false);
});

test("a widget goes with its settings after a question", async () => {
  const { user, saved } = await backend(withWidgets(["a"]));
  await user.click(await row(/^Remove$/));
  expect(screen.getByText("Remove Clock and its settings?")).toBeTruthy();
  expect(saved.calls).toEqual([]);
  await user.click(await row(/^Remove$/));
  await waitFor(() => expect(saved.calls).toEqual([["remove_instance", { id: "a" }]]));
});

test("a missing folder can be removed", async () => {
  const start = withWidgets([]);
  start.widgets = [];
  start.missingLocal = [{ id: "mine", folder: "C:\\mine", bundled: null, afterRemove: null }];
  const { user, saved } = await backend(start);
  await user.click(available().getByRole("button", { name: /mine.*Its folder is missing/ }));
  await user.click(await row(/^Remove widget$/));
  expect(saved.calls).toEqual([]);
  await user.click(await row(/^Remove widget$/));
  await waitFor(() => expect(saved.calls).toEqual([["remove_widget", { id: "mine" }]]));
  await screen.findByText("Switch on a widget on the left to put it on your taskbar.");
});

test("a list of own widgets that cannot be read is told on every page", async () => {
  const path = "C:\\data\\local.json";
  const start = { ...withWidgets(["a"]), localUnreadable: path };
  const { user } = await backend(start);
  const told = () => screen.getByText(/^Perchbar cannot read the list of your own widgets/).textContent?.replace(/\s+/g, " ");
  // A file that was only locked for a moment is still good.
  expect(told()).toMatch(/restart Perchbar.*If this message stays, close Perchbar, delete /i);
  expect(told()).toContain(`delete ${path}, start Perchbar and load your folders again`);
  await user.click(gear());
  expect(told()).toContain(path);
});

test("a switch that is locked tells why", async () => {
  await backend(ownClock(["a"]));
  const why = (name: RegExp) => {
    const box = available().getByRole("switch", { name });
    return document.getElementById(box.getAttribute("aria-describedby") ?? "")?.textContent;
  };
  expect(why(/World Clock/)).toBe("Your own widget has this id");
  cleanup();
  clearMocks();
  const start = withWidgets([]);
  await backend(start);
  // One that works has nothing to explain.
  expect(available().getByRole("switch", { name: /Clock/ }).hasAttribute("aria-describedby")).toBe(false);
});

/** A widget of their own, with the id of the World Clock of Perchbar. */
function ownClock(ids: string[]): StateView {
  const start = withWidgets(ids);
  start.widgets[0] = { ...start.widgets[0], local: true, folder: "C:\\clock", bundled: "World Clock", afterRemove: { name: "World Clock", bundled: true } };
  return start;
}

const NOT_USED = /^World Clock\s*Your own widget has this id$/;
const BOTH = /^Perchbar also has a widget with the id clock: World Clock\. Yours goes first\./;

test("an own widget with the id of one of Perchbar says so on its page", async () => {
  const { user, saved } = await backend(ownClock(["a"]));
  await user.click(gear());
  expect(available().getByRole<HTMLInputElement>("switch", { name: /World Clock/ }).disabled).toBe(true);
  // The row opens the copy on the taskbar.
  await user.click(available().getByRole("button", { name: NOT_USED }));
  expect(editor("Clock")).toBeTruthy();
  expect(screen.getByText(BOTH)).toBeTruthy();
  await user.click(await row(/^Remove widget$/));
  expect(screen.getByText(/The folder stays\. World Clock of Perchbar is then under Available widgets\.$/)).toBeTruthy();
  expect(saved.calls).toEqual([]);
});

test("the question before Remove names what comes after it", async () => {
  const cases: [WidgetView["afterRemove"], RegExp][] = [
    [{ name: "World Clock", bundled: true }, /The folder stays\. World Clock of Perchbar is then under Available widgets\.$/],
    [{ name: "Copied clock", bundled: false }, /The folder stays\. Copied clock in the widgets folder is then under Available widgets\. To remove that one too, delete its folder\.$/],
    [null, /The folder stays\.$/],
  ];
  for (const [afterRemove, question] of cases) {
    const start = ownClock(["a"]);
    start.widgets[0] = { ...start.widgets[0], afterRemove };
    const { user } = await backend(start);
    await user.click(await row(/^Remove widget$/));
    expect(screen.getByText(question)).toBeTruthy();
    cleanup();
    clearMocks();
  }
});

test("the same without a copy, and while the folder is missing", async () => {
  for (const missing of [false, true]) {
    const start = ownClock([]);
    if (missing) {
      start.widgets = [];
      start.missingLocal = [{ id: "clock", folder: "C:\\clock", bundled: "World Clock", afterRemove: { name: "World Clock", bundled: true } }];
    }
    const { user } = await backend(start);
    await user.click(available().getByRole("button", { name: NOT_USED }));
    expect(screen.getByText(BOTH)).toBeTruthy();
    await user.click(await row(/^Remove widget$/));
    expect(screen.getByText(/World Clock of Perchbar is then under Available widgets\.$/)).toBeTruthy();
    cleanup();
    clearMocks();
  }
});

test("another own widget says nothing about Perchbar", async () => {
  const start = ownClock(["a"]);
  start.widgets[0].bundled = null;
  await backend(start);
  expect(screen.queryByText(/Perchbar also has/)).toBeNull();
  expect(screen.queryByText("Your own widget has this id")).toBeNull();
});

test("switching off a member of a group opens that widget", async () => {
  const start = twoWidgets();
  start.instances.push({ ...start.instances[1], id: "c" });
  start.groups = [{ id: "g", members: ["a", "b", "c"], interval: 8 }];
  start.order = ["g"];
  const { user } = await backend(start);
  await user.click(onTaskbar().getByRole("button", { name: /^Group of 3/ }));
  await user.click(rowSwitch());
  await waitFor(() => expect(available().getByRole("switch", { name: CLOCK })).toBeTruthy());
  expect(onTaskbar().queryByRole("switch", { name: CLOCK })).toBeNull();
  expect(onTaskbar().getByRole("button", { name: /^Group of 2/ })).toBeTruthy();
  await waitFor(() => expect(document.activeElement).toBe(rowSwitch()));
  expect(editor("Clock")).toBeTruthy();
});

test("moving a widget sends only what is on the taskbar", async () => {
  const start = twoWidgets();
  start.instances.push({ ...start.instances[0], id: "off", hidden: true });
  start.order = ["a", "off", "b"];
  const { user, saved } = await backend(start);
  await user.click(await row(/^Move Clock down$/));
  await waitFor(() => expect(saved.calls).toEqual([["set_order", { order: ["b", "a"] }]]));
});

test("a double click on Add another adds one copy", async () => {
  const { user, saved } = await backend(withWidgets(["a"]));
  await user.click(await row(/^Add another$/));
  await waitFor(() => expect(editor("Clock 2")).toBeTruthy());
  // The second click lands on the button of the new page.
  (await row(/^Add another$/)).dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 2 }));
  await new Promise((done) => setTimeout(done));
  expect(saved.calls).toHaveLength(1);
});

test("the second click of a double click leaves the next row alone", async () => {
  const { saved } = await backend(twoWidgets());
  rowSwitch().dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, detail: 2 }));
  await new Promise((done) => setTimeout(done));
  expect(saved.calls).toEqual([]);
  expect(rowSwitch().checked).toBe(true);
});

test("a widget on the taskbar says that its folder is missing", async () => {
  const start = withWidgets(["a"]);
  start.widgets = [];
  start.instances[0].status = { state: "error", text: null, message: "This widget is not installed" };
  start.missingLocal = [{ id: "clock", folder: "C:\\clock", bundled: null, afterRemove: null }];
  await backend(start);
  expect(onTaskbar().getByText("Its folder is missing")).toBeTruthy();
});

test("a wrong setting that is left behind is told on the next page", async () => {
  const { user } = await backend(withWidgets(["a"]));
  await user.click(gear());
  const field = screen.getByLabelText("Extra space at the edge");
  await user.clear(field);
  await user.type(field, "9999");
  await user.click(onTaskbar().getByRole("button", { name: /^Clock/ }));
  expect((await screen.findByRole("alert")).textContent).toBe(
    "Extra space at the edge was not saved. Use a whole number from 0 to 2000",
  );
  expect(editor("Clock")).toBeTruthy();
});

test("a setting that fails after its page is gone still says so", async () => {
  const { user, saved } = await backend(withWidgets(["a"]));
  await user.click(gear());
  saved.fail = "set_side";
  let release = () => {};
  const held = new Promise<void>((done) => (release = done));
  saved.gate = held;
  await user.selectOptions(screen.getByLabelText("Position on the taskbar"), "left");
  await user.click(onTaskbar().getByRole("button", { name: /^Clock/ }));
  release();
  expect((await screen.findByRole("alert")).textContent).toBe("Position on the taskbar was not saved. Disk full");
});

test("a save that waits goes to its own widget after the page changes", async () => {
  const start = twoWidgets();
  const text = { key: "city", label: "City", kind: "text" as const, default: null, options: [], required: false };
  start.widgets[0].settings = [text, { ...text, key: "note", label: "Note" }];
  start.widgets[1].settings = [text];
  const { user, saved } = await backend(start);
  saved.slow = "update_settings";
  await user.type(await screen.findByLabelText("City"), "Oslo");
  await user.type(screen.getByLabelText("Note"), "Work");
  await user.click(onTaskbar().getByRole("button", { name: /^Weather/ }));
  saved.slow = "";
  saved.finish();
  const saves = () => saved.calls.filter(([cmd]) => cmd === "update_settings");
  await waitFor(() => expect(saves()).toHaveLength(2));
  expect(saves().map(([, args]) => args.id)).toEqual(["a", "a"]);
  expect((saves()[1][1].settings as Args).note).toBe("Work");
});

test("a change to a group that waits goes to that group after the page changes", async () => {
  const start = withWidgets(["a", "b", "c", "d"]);
  start.groups = [
    { id: "g1", members: ["a", "b"], interval: 8 },
    { id: "g2", members: ["c", "d"], interval: 8 },
  ];
  start.order = ["g1", "g2"];
  const { user, saved } = await backend(start);
  const groups = () => onTaskbar().getAllByRole("button", { name: /^Group of 2/ });
  await user.click(groups()[0]);
  saved.slow = "update_group";
  await user.click(within(screen.getByRole("main")).getByRole("button", { name: "Move Clock down" }));
  const interval = screen.getByLabelText("Rotate every");
  await user.clear(interval);
  await user.type(interval, "20");
  await user.click(groups()[1]);
  saved.slow = "";
  saved.finish();
  const sent = () => saved.calls.filter(([cmd]) => cmd === "update_group");
  await waitFor(() => expect(sent()).toHaveLength(2));
  expect(sent().map(([, args]) => args.id)).toEqual(["g1", "g1"]);
});

const PICK = "plugin:dialog|open";
const loadFolder = () => row(/^Load from folder\.\.\.$/);

test("Load from folder opens the picker at once", async () => {
  const { user, saved } = await backend(withWidgets(["a"]));
  await user.click(await loadFolder());
  await waitFor(() => expect(saved.calls).toEqual([[PICK, {}]]));
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("cancelling the picker changes nothing", async () => {
  const { user, saved } = await backend(withWidgets(["a"]));
  await user.click(await loadFolder());
  await new Promise((done) => setTimeout(done));
  expect(saved.calls).toEqual([[PICK, {}]]);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(editor("Clock")).toBeTruthy();
});

test("a folder is installed after approval", async () => {
  const { user, saved } = await backend(withWidgets(["a"]));
  saved.picked = "C:\\mine";
  await user.click(await loadFolder());
  const dialog = within(await screen.findByRole("dialog", { name: "Load from folder" }));
  expect(dialog.getByText("example.com")).toBeTruthy();
  expect(saved.calls.map(([cmd]) => cmd)).toEqual([PICK, "inspect_folder"]);
  await user.click(dialog.getByRole("button", { name: "Install" }));
  await waitFor(() => expect(editor("Mine")).toBeTruthy());
  expect(saved.calls.at(-1)).toEqual([
    "install_local",
    { path: "C:\\mine", permissions: { network: ["example.com"], media: false, battery: false, load: false }, replace: false },
  ]);
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("Cancel in the review installs nothing", async () => {
  const { user, saved } = await backend(withWidgets(["a"]));
  saved.picked = "C:\\mine";
  await user.click(await loadFolder());
  const dialog = within(await screen.findByRole("dialog"));
  await user.click(dialog.getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(saved.calls.map(([cmd]) => cmd)).toEqual([PICK, "inspect_folder"]);
  // And it can be opened again.
  await user.click(await loadFolder());
  await screen.findByRole("dialog");
});

test("a folder with errors cannot be installed", async () => {
  const { user, saved } = await backend(withWidgets(["a"]));
  saved.picked = "C:\\mine";
  saved.report = { ...REPORT, errors: ["widget.js is missing"] };
  await user.click(await loadFolder());
  const dialog = within(await screen.findByRole("dialog"));
  expect(dialog.getByRole("alert").textContent).toContain("widget.js is missing");
  expect(dialog.queryByRole("button", { name: /Install/ })).toBeNull();
  await user.click(dialog.getByRole("button", { name: "Close" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

test.each([
  [PICK, "Cannot open the folder picker"],
  ["inspect_folder", "Disk full"],
])("a failed %s shows above the page", async (cmd, message) => {
  const { user, saved } = await backend(withWidgets(["a"]));
  saved.picked = "C:\\mine";
  saved.fail = cmd;
  await user.click(await loadFolder());
  expect((await screen.findByRole("alert")).textContent).toBe(message);
  expect(editor("Clock")).toBeTruthy();
});

/** What a screen reader and the keyboard are left with. */
const focused = () => document.activeElement;
const buttonIn = (name: string) => within(screen.getByRole("main")).getByRole("button", { name });

/** A button that keeps the focus while its command runs. */
function waiting(button: HTMLElement) {
  expect(button.getAttribute("aria-disabled")).toBe("true");
  // Chromium takes the focus from a button that becomes disabled.
  expect((button as HTMLButtonElement).disabled).toBe(false);
  expect(focused()).toBe(button);
}

test("the question before removing takes the focus, and Cancel gives it back", async () => {
  const { user, saved } = await backend(withWidgets(["a"]));
  await user.click(await row(/^Remove$/));
  const question = screen.getByRole("group", { name: "Remove Clock and its settings?" });
  const cancel = within(question).getByRole("button", { name: "Cancel" });
  await waitFor(() => expect(focused()).toBe(cancel));
  await user.keyboard("{Enter}");
  await waitFor(() => expect(focused()).toBe(buttonIn("Remove")));
  expect(saved.calls).toEqual([]);
});

test("a widget that cannot be removed says why and keeps the focus there", async () => {
  const { user, saved } = await backend(withWidgets(["a"]));
  saved.fail = "remove_instance";
  await user.click(await row(/^Remove$/));
  await user.click(buttonIn("Remove"));
  expect((await screen.findByRole("alert")).textContent).toBe("Disk full");
  await waitFor(() => expect(focused()).toBe(buttonIn("Remove")));
  expect(screen.queryByRole("group", { name: /^Remove Clock/ })).toBeNull();
});

test("after removing a widget the focus is on the one that opens", async () => {
  const { user } = await backend(twoWidgets());
  await user.click(await row(/^Remove$/));
  await user.click(buttonIn("Remove"));
  await waitFor(() => expect(editor("Weather")).toBeTruthy());
  await waitFor(() => expect(focused()).toBe(onTaskbar().getByRole("button", { name: /^Weather/ })));
});

test("after removing the last widget the focus is still in the lists", async () => {
  const { user } = await backend(withWidgets(["a"]));
  await user.click(await row(/^Remove$/));
  await user.click(buttonIn("Remove"));
  await waitFor(() => expect(focused()).toBe(available().getByRole("button", { name: /^Clock/ })));
});

test("allowing a widget from the page of a copy moves on to its switch", async () => {
  const start = withWidgets(["a"]);
  start.widgets[0].blocked = REVIEW;
  const { user, saved } = await backend(start);
  let release = () => {};
  saved.gate = new Promise<void>((done) => (release = done));
  await user.click(await row(/^Allow$/));
  waiting(buttonIn("Allow"));
  await user.click(buttonIn("Allow"));
  release();
  const box = screen.getByRole("switch", { name: "Show on the taskbar" });
  await waitFor(() => expect(focused()).toBe(box));
  expect(saved.calls).toHaveLength(1);
});

test("an approval that fails keeps the focus on Allow", async () => {
  const { user, saved } = await backend(neverAdded({ blocked: REVIEW, firstReview: true }));
  saved.fail = "approve_permissions";
  await user.click(available().getByRole("button", { name: new RegExp(REVIEW) }));
  await user.click(buttonIn("Allow"));
  expect((await screen.findByRole("alert")).textContent).toBe("Disk full");
  expect(focused()).toBe(buttonIn("Allow"));
});

test("Reload keeps the focus", async () => {
  const start = withWidgets(["a"]);
  start.widgets[0].local = true;
  const { user, saved } = await backend(start);
  let release = () => {};
  saved.gate = new Promise<void>((done) => (release = done));
  await user.click(await row(/^Reload$/));
  waiting(buttonIn("Reload"));
  release();
  await waitFor(() => expect(buttonIn("Reload").getAttribute("aria-disabled")).toBeNull());
});

test("the review of a folder starts at its title and ends at the switch", async () => {
  const { user, saved } = await backend(withWidgets(["a"]));
  saved.picked = "C:\\mine";
  await user.click(await loadFolder());
  const dialog = within(await screen.findByRole("dialog"));
  // Not on Install, which would skip what the widget asks for.
  expect(focused()).toBe(dialog.getByRole("heading", { name: "Load from folder" }));
  await user.click(dialog.getByRole("button", { name: "Install" }));
  await waitFor(() => expect(editor("Mine")).toBeTruthy());
  await waitFor(() => expect(focused()).toBe(screen.getByRole("switch", { name: "Show on the taskbar" })));
});

test("moving a widget says where it is now", async () => {
  const { user, saved } = await backend(twoWidgets());
  const said = screen.getByRole("status");
  expect(said.textContent).toBe("");
  // The mock does not keep an order by itself.
  saved.view.order = ["b", "a"];
  await user.click(await row(/^Move Clock down$/));
  await waitFor(() => expect(said.textContent).toBe("Clock, 2 of 2"));
});

test("a secret names its field on every button and keeps the focus", async () => {
  const start = withWidgets(["a"]);
  start.widgets[0].settings = [
    { key: "key", label: "API key", kind: "secret", default: null, options: [], required: true },
  ];
  start.instances[0].secretsSet = ["key"];
  const { user } = await backend(start);
  buttonIn("Remove API key");
  await user.click(buttonIn("Replace API key"));
  const field = screen.getByLabelText(/^API key/);
  expect(field.getAttribute("aria-required")).toBe("true");
  await waitFor(() => expect(focused()).toBe(field));
  await user.keyboard("{Escape}");
  await waitFor(() => expect(focused()).toBe(buttonIn("Replace API key")));
});

test("required settings say so, and a list says what is wrong with it", async () => {
  const start = withWidgets(["a"]);
  const text = { key: "city", label: "City", kind: "text" as const, default: null, options: [], required: true };
  start.widgets[0].settings = [text, { ...text, key: "coins", label: "Coins", kind: "list", default: ["btc"] }];
  const { user } = await backend(start);
  expect(screen.getByLabelText(/^City/).getAttribute("aria-required")).toBe("true");
  screen.getByRole("group", { name: /^Coins.*required$/ });
  const entry = screen.getByLabelText("Coins, entry 1");
  expect(entry.getAttribute("aria-describedby")).toBeNull();
  await user.type(entry, "x".repeat(201));
  const id = entry.getAttribute("aria-describedby");
  expect(document.getElementById(id!)?.textContent).toBe("Each entry is at most 200 characters");
});

/** A page with a list that suggests devices. `seen.now` is what the backend tells. */
async function suggesting(now: BatteryDevices | null, entries: string[] = [], part: Partial<WidgetView> = {}) {
  const start = withWidgets(["a"]);
  const field = { key: "devices", label: "Devices", kind: "list" as const, default: [], options: [], required: false };
  Object.assign(start.widgets[0], { settings: [{ ...field, suggest: "battery-devices" }] }, part);
  start.instances[0].settings = { devices: entries };
  const seen = { now, asked: 0 };
  const { saved, user } = await backend(start, seen);
  const saves = () => saved.calls.filter(([cmd]) => cmd === "update_settings").map(([, args]) => args.settings);
  return { seen, saved, user, saves };
}

const BUDS = { name: "Ann's Buds", kind: "headset" as const, level: 80 };
const MOUSE = { name: "Mouse", kind: "mouse" as const, level: 15 };
const PAD = { name: "Pad", kind: "controller" as const, level: 50 };
const connected = (...devices: BatteryDevices["devices"]): BatteryDevices => ({ reading: true, devices });
const suggestions = () =>
  within(screen.getByRole("group", { name: "Connected now" }))
    .queryAllByRole("button")
    .map((b) => b.textContent?.replace(/\s+/g, " ").trim());
const addDevice = (name: string) => screen.findByRole<HTMLButtonElement>("button", { name });

test("a click on a connected device adds its whole name and saves", async () => {
  const { user, saves } = await suggesting(connected(BUDS, MOUSE, PAD), ["old"]);
  await addDevice("Add Ann's Buds 80%");
  expect(suggestions()).toEqual(["Add Ann's Buds 80%", "Add Mouse 15%", "Add Pad 50%"]);
  await user.click(await addDevice("Add Mouse 15%"));
  await waitFor(() => expect(saves()).toEqual([{ devices: ["old", "Mouse"] }]));
  expect(screen.getByLabelText<HTMLInputElement>("Devices, entry 2").value).toBe("Mouse");
  expect(suggestions()).toEqual(["Add Ann's Buds 80%", "Add Pad 50%"]);
});

test("the focus goes to the next device, and to Add after the last one", async () => {
  const { user } = await suggesting(connected(BUDS, MOUSE, PAD));
  await user.click(await addDevice("Add Mouse 15%"));
  await waitFor(() => expect(focused()).toBe(screen.getByRole("button", { name: "Add Pad 50%" })));
  await user.keyboard("{Enter}");
  await waitFor(() => expect(focused()).toBe(screen.getByRole("button", { name: "Add Ann's Buds 80%" })));
  await user.keyboard("{Enter}");
  await waitFor(() => expect(focused()).toBe(screen.getByRole("button", { name: "Add" })));
  screen.getByText("Every connected device is in the list.");
});

test("a picked device takes the place of an empty row, and keeps what is typed", async () => {
  const { user, saves } = await suggesting(connected(MOUSE));
  await user.click(await addDevice("Add"));
  await user.type(screen.getByLabelText("Devices, entry 1"), "keys");
  await user.click(screen.getByRole("button", { name: "Add" }));
  await user.click(await addDevice("Add Mouse 15%"));
  await waitFor(() => expect(saves()).toEqual([{ devices: ["keys", "Mouse"] }]));
  expect(screen.queryByLabelText("Devices, entry 3")).toBeNull();
});

test("a full list takes no more devices", async () => {
  const { user, saves } = await suggesting(
    connected(BUDS, MOUSE),
    Array.from({ length: 49 }, (_, i) => `row ${i}`),
  );
  await user.click(await addDevice("Add Mouse 15%"));
  await waitFor(() => expect(saves().length).toBe(1));
  expect((await addDevice("Add Ann's Buds 80%")).disabled).toBe(true);
  await waitFor(() => expect(focused()).toBe(screen.getByLabelText("Devices, entry 50")));
});

test("the devices follow what connects while the page is open", async () => {
  const { seen } = await suggesting(connected());
  await screen.findByText("No connected device tells Windows its battery level.");
  seen.now = connected(MOUSE);
  await emit("perchbar://state-changed");
  await addDevice("Add Mouse 15%");
  seen.now = connected({ ...MOUSE, level: 14 });
  await emit("perchbar://state-changed");
  await addDevice("Add Mouse 14%");
  seen.now = { reading: false, devices: [] };
  await emit("perchbar://state-changed");
  await screen.findByText("Put this widget on your taskbar to see your devices.");
  expect(suggestions()).toEqual([]);
});

test("a name is shown as text", async () => {
  await suggesting(connected({ ...PAD, name: "<img src=x>" }));
  await addDevice("Add <img src=x> 50%");
  expect(document.querySelector("img")).toBeNull();
});

test("without an answer about the devices the list still works", async () => {
  const { seen, user, saves } = await suggesting(null);
  await waitFor(() => expect(seen.asked).toBe(1));
  expect(screen.queryByRole("group", { name: "Connected now" })).toBeNull();
  await user.click(screen.getByRole("button", { name: "Add" }));
  await user.keyboard("keys{Enter}");
  await waitFor(() => expect(saves()).toEqual([{ devices: ["keys"] }]));
});

test("devices are not asked for a list without suggest or a widget that waits for approval", async () => {
  const plain = { key: "coins", label: "Coins", kind: "list" as const, default: [], options: [], required: false };
  for (const part of [{ settings: [plain] }, { blocked: REVIEW }]) {
    const { seen } = await suggesting(connected(MOUSE), [], part);
    await emit("perchbar://state-changed");
    await new Promise((done) => setTimeout(done));
    expect(seen.asked).toBe(0);
    expect(screen.queryByText("Connected now")).toBeNull();
    cleanup();
    clearMocks();
  }
});
