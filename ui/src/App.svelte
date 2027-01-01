<script lang="ts">
  import { onMount, tick } from "svelte";
  import {
    addInstance,
    FOCUS_UPDATE,
    FOCUS_WHATS_NEW,
    getState,
    inspectFolder,
    onFocus,
    onStateChanged,
    pickFolder,
    sendReady,
    setHidden,
    type CommandError,
    type FolderReport,
    type StateView,
  } from "./api";
  import type { AvailableRow } from "./lib/available";
  import AvailableList from "./lib/AvailableList.svelte";
  import AppSettings from "./lib/AppSettings.svelte";
  import GroupEditor from "./lib/GroupEditor.svelte";
  import { instanceLabels } from "./lib/form";
  import { latestRefresher } from "./lib/latest";
  import type { Page } from "./lib/page";
  import LoadFolderDialog from "./lib/LoadFolderDialog.svelte";
  import { keyedSavers } from "./lib/saving";
  import WidgetEditor from "./lib/WidgetEditor.svelte";
  import WidgetList from "./lib/WidgetList.svelte";
  import WidgetPage from "./lib/WidgetPage.svelte";
  import WhatsNew from "./lib/WhatsNew.svelte";

  let view: StateView | null = $state(null);
  let loadError: string | null = $state(null);
  let notice: string | null = $state(null);
  /** Null until there is something to show. */
  let page: Page | null = $state(null);
  /** Goes up on every state change; open logs refetch on it. */
  let changes = $state(0);
  /** The picked widget folder under review. */
  let report: FolderReport | null = $state(null);
  /** Between the click on Load from folder and the review. */
  let loading = false;
  /** Counts up each time What's new is asked for, so it starts at the top again. */
  let news = $state(0);
  /** What's new takes the focus when asked for, not after a failed read. */
  let focusNews = false;
  let main: HTMLElement | undefined = $state();

  // What takes the place of something else starts at its top.
  $effect(() => {
    void [page, news];
    if (main) main.scrollTop = 0;
  });

  // A message is at the top.
  $effect(() => {
    if (notice && main) main.scrollTop = 0;
  });

  /** What's new belongs to the settings. */
  const inSettings = $derived(page?.kind === "settings" || page?.kind === "news");

  /** Shown instance ids in strip order, group members in place of their group. */
  const stripInstances = $derived.by(() => {
    if (!view) return [];
    const groups = new Map(view.groups.map((g) => [g.id, g.members]));
    const ids = view.order.flatMap((id) => groups.get(id) ?? [id]);
    const known = new Set(view.instances.filter((i) => !i.hidden).map((i) => i.id));
    return ids.filter((id) => known.has(id));
  });
  // Numbered in the order they were added, so names stay put on reorder.
  const labels = $derived(view ? instanceLabels(view.instances, view.widgets) : {});
  const itemId = $derived(page?.kind === "item" ? page.id : null);
  const selected = $derived(view?.instances.find((i) => i.id === itemId));
  const selectedWidget = $derived(view?.widgets.find((w) => w.id === selected?.widget));
  const selectedGroup = $derived(view?.groups.find((g) => g.id === itemId));

  /** A focus request for an instance the state does not have yet. */
  let wantedId: string | null = null;

  /**
   * Refetches the state. Resolves once state at least as new as this fetch
   * is in, so callers that await it read what they just changed.
   */
  const refresh = latestRefresher(
    getState,
    (next) => {
      view = next;
      loadError = null;
      reconcilePage();
    },
    (e) => (loadError = (e as CommandError).message),
  );

  /** Every change to one group waits for the one before it. */
  const forGroup = keyedSavers(() => refresh());
  let list: WidgetList | undefined = $state();
  let settings: AppSettings | undefined = $state();

  /** Where the page goes with this state: null when what it was about is gone. */
  function pageIn(v: StateView): Page | null {
    if (!page || !("id" in page)) return page;
    const { id } = page;
    if (page.kind === "item") {
      return v.instances.some((i) => i.id === id) || v.groups.some((g) => g.id === id) ? page : null;
    }
    // It may have got a copy, or its folder came back or went.
    const copy = v.instances.find((i) => i.widget === id);
    if (copy) return { kind: "item", id: copy.id };
    const kind = v.widgets.some((w) => w.id === id)
      ? "widget"
      : v.missingLocal.some((m) => m.id === id)
        ? "missing"
        : null;
    if (kind === page.kind) return page;
    return kind && { kind, id };
  }

  function reconcilePage() {
    if (!view) return;
    if (wantedId && view.instances.some((i) => i.id === wantedId)) {
      page = { kind: "item", id: wantedId };
      wantedId = null;
    } else {
      const next = pageIn(view);
      const first = stripInstances[0];
      page = next ?? (first ? { kind: "item", id: first } : null);
    }
  }

  function open(next: Page) {
    page = next;
    wantedId = null;
    notice = null;
  }

  function showNews() {
    news++;
    focusNews = true;
    open({ kind: "news" });
  }

  const select = (id: string) => open({ kind: "item", id });

  /** Ids whose switch is being saved, so a second click does nothing. */
  const switching = new Set<string>();

  /** Runs `change` for one switch and shows what came of it. */
  async function switchOne(id: string, change: () => Promise<void>) {
    if (switching.has(id)) return;
    switching.add(id);
    let failed: string | null = null;
    try {
      await change();
    } catch (e) {
      failed = (e as CommandError).message;
    }
    await refresh();
    await tick();
    if (failed) notice = failed;
    switching.delete(id);
  }

  /**
   * Focuses a switch that took the place of the one just used. Not when the
   * user went on to something else.
   */
  function focusSwitch(selector: string) {
    if (document.activeElement === document.body) document.querySelector<HTMLElement>(selector)?.focus();
  }

  const inList = (id: string) => `[data-switch="${CSS.escape(id)}"]`;
  const ON_PAGE = "[data-page-switch]";

  /** Puts a copy on the taskbar or takes it off, from its page. */
  function setShown(id: string, on: boolean): Promise<void> {
    notice = null;
    return switchOne(id, () => setHidden(id, !on));
  }

  /** The same from a list: its page opens, and the row goes to the other list. */
  async function switchInList(id: string, on: boolean) {
    if (switching.has(id)) return;
    select(id);
    await setShown(id, on);
    focusSwitch(inList(id));
  }

  /** Adds a copy, which opens. `focus` picks the switch that gets the focus. */
  async function add(widget: string, focus: (id: string) => string) {
    if (switching.has(widget)) return;
    notice = null;
    let added: string | null = null;
    await switchOne(widget, async () => {
      added = wantedId = await addInstance(widget);
    });
    if (added) focusSwitch(focus(added));
  }

  function showRow(row: AvailableRow): Promise<void> {
    return row.kind === "instance" ? switchInList(row.id, true) : add(row.id, inList);
  }

  async function loadFolder() {
    if (loading) return;
    loading = true;
    notice = null;
    try {
      const path = await pickFolder().catch(() => {
        throw { message: "Cannot open the folder picker" };
      });
      if (path !== null) report = await inspectFolder(path);
    } catch (e) {
      notice = (e as CommandError).message;
    } finally {
      loading = false;
    }
  }

  async function installed(id: string) {
    report = null;
    open({ kind: "widget", id });
    // Its old copies may have come back with it: then one of those.
    reconcilePage();
    // The dialog gives the focus back to its button; the switch comes next.
    await tick();
    document.querySelector<HTMLElement>(ON_PAGE)?.focus();
  }

  /** What the page was about is gone: the focus goes to what opens instead. */
  async function removed() {
    await refresh();
    await tick();
    if (document.activeElement !== document.body) return;
    const rows = document.querySelector("aside .lists");
    (rows?.querySelector<HTMLElement>("[aria-current]") ?? rows?.querySelector<HTMLElement>(".select"))?.focus();
  }

  async function backToSettings() {
    open({ kind: "settings" });
    await tick();
    settings?.focusWhatsNew();
  }

  async function showUpdate() {
    open({ kind: "settings" });
    // The page may still be loading, or not know about the update yet.
    await refresh();
    await tick();
    settings?.focusUpdate();
  }

  function focusRequested(id: string) {
    if (id === FOCUS_WHATS_NEW) {
      showNews();
      return;
    }
    if (id === FOCUS_UPDATE) {
      void showUpdate();
    } else if (view?.instances.some((i) => i.id === id)) {
      select(id);
    } else {
      wantedId = id;
      void refresh();
    }
  }

  async function stateChanged() {
    await refresh();
    changes++;
  }

  onMount(() => {
    const stops: (() => void)[] = [];
    let gone = false;
    const keep = (un: () => void) => (gone ? un() : stops.push(un));

    void refresh();
    Promise.all([onStateChanged(() => void stateChanged()), onFocus(focusRequested)]).then(
      ([a, b]) => {
        keep(a);
        keep(b);
        // Only now can a focus request be heard.
        if (!gone) void sendReady();
      },
      () => (loadError = "Cannot listen for changes from Perchbar"),
    );
    return () => {
      gone = true;
      for (const un of stops) un();
    };
  });
</script>

<div class="layout">
  <aside>
    <div class="lists">
      <h1>On your taskbar</h1>
      {#if view}
        <WidgetList
          bind:this={list}
          {view}
          {forGroup}
          {labels}
          selectedId={itemId}
          onselect={select}
          onshow={switchInList}
          onchanged={refresh}
          onerror={(m) => (notice = m)}
        />
      {/if}
      <h1>Available widgets</h1>
      {#if view}
        <AvailableList {view} {labels} {page} onselect={open} onshow={showRow} />
      {/if}
    </div>
    <div class="load">
      <button type="button" class="btn" disabled={!view} onclick={loadFolder}>Load from folder...</button>
    </div>
    <div class="bottom">
      <button
        type="button"
        class="gear"
        class:selected={inSettings}
        aria-current={inSettings ? "true" : undefined}
        aria-label={view?.update?.version ? "Settings, new version available" : undefined}
        onclick={() => open({ kind: "settings" })}
      >
        <svg viewBox="0 0 16 16" aria-hidden="true">
          <circle cx="8" cy="8" r="2" />
          <path
            d="M6.9 1.8h2.2l.4 1.7 1.2.7 1.7-.5 1.1 1.9-1.3 1.2v1.4l1.3 1.2-1.1 1.9-1.7-.5-1.2.7-.4 1.7H6.9l-.4-1.7-1.2-.7-1.7.5-1.1-1.9 1.3-1.2V6.8L2.5 5.6l1.1-1.9 1.7.5 1.2-.7z"
          />
        </svg>
        <span>Settings</span>
        {#if view?.update?.version}<span class="dot" aria-hidden="true"></span>{/if}
      </button>
    </div>
  </aside>

  <main bind:this={main}>
    {#if notice}<p class="notice field-error" role="alert">{notice}</p>{/if}
    {#if loadError}<p class="notice field-error" role="alert">{loadError}</p>{/if}
    {#if view?.localUnreadable}
      <p class="notice field-error" role="alert">
        Perchbar cannot read the list of your own widgets, so they are not on the taskbar. Restart Perchbar first. If this
        message stays, close Perchbar, delete {view.localUnreadable}, start Perchbar and load your folders again. The settings of your widgets stay.
      </p>
    {/if}
    <!-- After a failed read the page stays, with what is typed in it. -->
    {#if !view}
      {#if !loadError}<p class="muted">Loading</p>{/if}
    {:else if page?.kind === "settings"}
      <AppSettings
        bind:this={settings}
        autostart={view.autostart}
        autostartNote={view.autostartNote}
        side={view.side}
        edgeOffset={view.edgeOffset}
        showDots={view.showDots}
        checkUpdates={view.checkUpdates}
        autoUpdate={view.autoUpdate}
        update={view.update}
        version={view.version}
        onchanged={refresh}
        onwhatsnew={showNews}
        onlost={(m) => (notice = m)}
      />
    {:else if page?.kind === "news"}
      {#key news}
        <WhatsNew
          version={view.version}
          found={view.update?.version ?? null}
          notes={view.update?.notes ?? null}
          takeFocus={() => {
            const asked = focusNews;
            focusNews = false;
            return asked;
          }}
          onback={backToSettings}
        />
      {/key}
    {:else if selectedGroup}
      {#key selectedGroup.id}
        {@const groupId = selectedGroup.id}
        <GroupEditor
          group={selectedGroup}
          current={() => view?.groups.find((g) => g.id === groupId)}
          saver={forGroup(groupId)}
          {labels}
          onselect={select}
          focusRow={(id) => list?.focusRow(id) ?? Promise.resolve()}
          onchanged={refresh}
        />
      {/key}
    {:else if selected}
      {#key selected.id}
        <WidgetEditor
          instance={selected}
          current={(id) => view?.instances.find((i) => i.id === id)}
          widget={selectedWidget}
          missing={view.missingLocal.find((m) => m.id === selected.widget)}
          label={labels[selected.id] ?? selected.widget}
          {changes}
          onchanged={refresh}
          onshow={(on) => setShown(selected.id, on)}
          onadd={() => add(selected.widget, () => ON_PAGE)}
          onremoved={removed}
        />
      {/key}
    {:else if page?.kind === "widget" || page?.kind === "missing"}
      {@const { id } = page}
      {#key id}
        <WidgetPage
          widget={view.widgets.find((w) => w.id === id)}
          missing={view.missingLocal.find((m) => m.id === id)}
          onchanged={refresh}
          onadd={() => add(id, () => ON_PAGE)}
          onremoved={removed}
        />
      {/key}
    {:else}
      <p class="muted">Switch on a widget on the left to put it on your taskbar.</p>
    {/if}
  </main>
</div>

<LoadFolderDialog
  {report}
  onchanged={refresh}
  oninstalled={installed}
  onclose={() => (report = null)}
/>

<style>
  .layout {
    display: grid;
    grid-template-columns: minmax(260px, 320px) 1fr;
    height: 100%;
  }

  aside {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    /* Only the lists scroll. */
    grid-template-rows: minmax(0, 1fr) auto auto;
    min-height: 0;
  }

  h1 {
    margin: 0;
    padding: 16px 12px 8px;
    font-size: 14px;
    line-height: 20px;
    font-weight: 600;
  }

  .lists {
    min-height: 0;
    overflow: auto;
    /* The same edges, scrollbar or not. */
    padding: 0 1px 0 12px;
    scrollbar-width: thin;
    scrollbar-gutter: stable;
  }

  .load {
    padding: 8px 12px 12px;
  }

  .bottom {
    padding: 8px 12px;
    border-top: 1px solid var(--divider);
  }

  .gear {
    position: relative;
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    min-height: 36px;
    padding: 6px 12px;
    border: none;
    border-radius: var(--radius);
    background: transparent;
    text-align: left;
    cursor: default;
  }

  .gear:hover {
    background: var(--subtle-hover);
  }

  .gear.selected {
    background: var(--selected);
  }

  /* Windows 11 selection pill, as in the lists. */
  .gear.selected::before {
    content: "";
    position: absolute;
    left: 0;
    top: 50%;
    width: 3px;
    height: 16px;
    margin-top: -8px;
    border-radius: 2px;
    background: var(--accent);
  }

  .gear svg {
    flex: none;
    width: 16px;
    height: 16px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.2;
    stroke-linejoin: round;
  }

  .dot {
    width: 8px;
    height: 8px;
    margin-left: auto;
    border-radius: 50%;
    background: var(--accent);
  }

  @media (max-height: 360px) {
    h1 {
      padding-block: 8px 4px;
    }

    .load,
    .bottom {
      padding-block: 4px;
    }
  }

  main {
    min-height: 0;
    overflow: auto;
    padding: 24px 32px;
    background: var(--layer);
    border-left: 1px solid var(--layer-stroke);
    border-top: 1px solid var(--layer-stroke);
    border-top-left-radius: var(--radius-large);
  }

  .notice {
    margin: 0 0 12px;
    overflow-wrap: anywhere;
  }

  /* Large Windows text makes the window small in CSS pixels: share it. */
  @media (max-width: 680px) {
    .layout {
      grid-template-columns: minmax(170px, 45%) minmax(0, 1fr);
    }

    main {
      padding: 16px;
    }
  }
</style>
