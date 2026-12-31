<script lang="ts">
  import { onMount, tick } from "svelte";
  import {
    FOCUS_UPDATE,
    FOCUS_WHATS_NEW,
    getState,
    onFocus,
    onStateChanged,
    sendReady,
    type CommandError,
    type StateView,
  } from "./api";
  import AddWidgetDialog from "./lib/AddWidgetDialog.svelte";
  import AppSettings from "./lib/AppSettings.svelte";
  import GroupEditor from "./lib/GroupEditor.svelte";
  import { instanceLabels } from "./lib/form";
  import { latestRefresher } from "./lib/latest";
  import type { Page } from "./lib/page";
  import { keyedSavers } from "./lib/saving";
  import WidgetEditor from "./lib/WidgetEditor.svelte";
  import WidgetList from "./lib/WidgetList.svelte";
  import WhatsNew from "./lib/WhatsNew.svelte";

  let view: StateView | null = $state(null);
  let loadError: string | null = $state(null);
  let notice: string | null = $state(null);
  /** Null until there is something to show. */
  let page: Page | null = $state(null);
  /** Goes up on every state change; open logs refetch on it. */
  let changes = $state(0);
  let adding = $state(false);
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

  /** What's new belongs to the settings. */
  const inSettings = $derived(page?.kind === "settings" || page?.kind === "news");

  /** Instance ids in strip order, group members in place of their group. */
  const stripInstances = $derived.by(() => {
    if (!view) return [];
    const groups = new Map(view.groups.map((g) => [g.id, g.members]));
    const ids = view.order.flatMap((id) => groups.get(id) ?? [id]);
    const known = new Set(view.instances.map((i) => i.id));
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

  /** Whether what the page is about is still there. */
  function pageStands(v: StateView): boolean {
    if (page?.kind !== "item") return page !== null;
    const { id } = page;
    return v.instances.some((i) => i.id === id) || v.groups.some((g) => g.id === id);
  }

  function reconcilePage() {
    if (!view) return;
    if (wantedId && view.instances.some((i) => i.id === wantedId)) {
      page = { kind: "item", id: wantedId };
      wantedId = null;
    } else if (!pageStands(view)) {
      const first = stripInstances[0];
      page = first ? { kind: "item", id: first } : null;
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
    <h1>On your taskbar</h1>
    <div class="list">
      {#if view}
        <WidgetList
          bind:this={list}
          {view}
          {forGroup}
          {labels}
          selectedId={itemId}
          onselect={select}
          onchanged={refresh}
          onerror={(m) => (notice = m)}
        />
      {/if}
    </div>
    <div class="add">
      <button type="button" class="btn" disabled={!view} onclick={() => (adding = true)}>
        <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M8 3v10M3 8h10" /></svg>
        Add widget
      </button>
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
        checkUpdates={view.checkUpdates}
        autoUpdate={view.autoUpdate}
        update={view.update}
        version={view.version}
        onchanged={refresh}
        onwhatsnew={showNews}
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
          widget={selectedWidget}
          missing={view.missingLocal.find((m) => m.id === selected.widget)}
          label={labels[selected.id] ?? selected.widget}
          {changes}
          onchanged={refresh}
          onremoved={() => (page = null)}
        />
      {/key}
    {:else}
      <p class="muted">Switch on a widget on the left to put it on your taskbar.</p>
    {/if}
  </main>
</div>

{#if view}
  <AddWidgetDialog
    open={adding}
    widgets={view.widgets}
    missing={view.missingLocal}
    onchanged={refresh}
    onclose={() => (adding = false)}
    onadded={(id) => {
      adding = false;
      wantedId = id;
      void refresh();
    }}
  />
{/if}

<style>
  .layout {
    display: grid;
    grid-template-columns: minmax(260px, 320px) 1fr;
    height: 100%;
  }

  aside {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    /* Only the list scrolls. */
    grid-template-rows: auto minmax(0, 1fr) auto auto;
    min-height: 0;
  }

  h1 {
    margin: 0;
    padding: 16px 12px 8px;
    font-size: 14px;
    line-height: 20px;
    font-weight: 600;
  }

  .list {
    min-height: 0;
    overflow: auto;
    /* The same edges, scrollbar or not. */
    padding: 0 1px 0 12px;
    scrollbar-width: thin;
    scrollbar-gutter: stable;
  }

  .add {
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
    /* Also there in a high contrast theme, which drops backgrounds. */
    forced-color-adjust: none;
  }

  @media (max-height: 360px) {
    h1 {
      padding-block: 8px 4px;
    }

    .add,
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
  }
</style>
