<script lang="ts">
  // The Settings page, for Perchbar itself: Start with Windows, where the
  // strip goes and how it looks, then version and updates, then the log folder and Quit.
  import { onDestroy, untrack } from "svelte";
  import {
    openLogFolder,
    quitApp,
    setAutostart,
    setEdgeOffset,
    setShowDots,
    setSide,
    type AutostartNote,
    type CommandError,
    type Side,
    type UpdateView,
  } from "../api";
  import { OFFSET_MAX, parseOffset } from "./offset";
  import UpdateSection from "./UpdateSection.svelte";

  interface Props {
    autostart: boolean;
    autostartNote: AutostartNote | null;
    side: Side;
    edgeOffset: number;
    showDots: boolean;
    checkUpdates: boolean;
    autoUpdate: boolean;
    /** Null in the Store version: nothing about updates is shown. */
    update: UpdateView | null;
    version: string;
    onchanged: () => Promise<void>;
    onwhatsnew: () => void;
    /** Why a setting was not saved, when that comes out after this page went. */
    onlost?: (message: string) => void;
  }

  let {
    autostart,
    autostartNote,
    side,
    edgeOffset,
    showDots,
    checkUpdates,
    autoUpdate,
    update,
    version,
    onchanged,
    onwhatsnew,
    onlost,
  }: Props = $props();

  // Kept apart: a prop cannot be read safely once the page is gone.
  const lost = untrack(() => onlost);
  let gone = false;

  function tellLost(what: string, why: string | null) {
    if (gone && why) lost?.(`${what} was not saved. ${why}`);
  }

  onDestroy(() => {
    gone = true;
    tellLost("Extra space at the edge", offsetError);
  });

  let updates: UpdateSection | undefined = $state();
  let section: HTMLElement | undefined = $state();

  /** Shows the update, if this version has that part. */
  export function focusUpdate() {
    updates?.focus();
  }

  export function focusWhatsNew() {
    section?.querySelector<HTMLElement>("[data-whats-new]")?.focus();
  }

  const NOTES: Record<AutostartNote, string> = {
    offInWindows: "Windows has this turned off. Turn it on in Settings > Apps > Startup.",
    managed: "This is managed by your organization.",
  };

  let error: string | null = $state(null);
  let busy = $state(false);
  // Of the two buttons at the bottom.
  let bottomError: string | null = $state(null);
  // What the user is typing; null shows the saved offset.
  let draft: string | null = $state(null);
  let offsetError: string | null = $state(null);

  async function toggle(e: Event) {
    const box = e.currentTarget as HTMLInputElement;
    // Not disabled while busy: that would drop keyboard focus.
    if (busy) {
      box.checked = !box.checked;
      return;
    }
    busy = true;
    error = null;
    try {
      await setAutostart(box.checked);
    } catch (err) {
      error = (err as CommandError).message;
      tellLost("Start with Windows", error);
    }
    // Show what Windows has now, whichever way it went.
    await onchanged();
    box.checked = autostart;
    busy = false;
  }

  let sideError: string | null = $state(null);
  // The pick being saved; null shows the saved position.
  let picking: Side | null = $state(null);
  // Saves run one after another, so the last pick wins.
  let sideSaves: Promise<void> = Promise.resolve();

  function pickSide(e: Event) {
    const picked = (e.currentTarget as HTMLSelectElement).value as Side;
    picking = picked;
    const save = (sideSaves = sideSaves.then(async () => {
      let failed: string | null = null;
      try {
        await setSide(picked);
      } catch (err) {
        failed = (err as CommandError).message;
        tellLost("Position on the taskbar", failed);
      }
      await onchanged();
      // A newer pick is still waiting: leave it on screen.
      if (save !== sideSaves) return;
      sideError = failed;
      picking = null;
    }));
  }

  async function commitOffset() {
    if (draft === null) return;
    const typed = draft;
    const dip = parseOffset(typed);
    if (dip === null) {
      offsetError = `Use a whole number from 0 to ${OFFSET_MAX}`;
      return;
    }
    offsetError = null;
    if (dip !== edgeOffset) {
      try {
        await setEdgeOffset(dip);
      } catch (err) {
        offsetError = (err as CommandError).message;
        tellLost("Extra space at the edge", offsetError);
        return;
      }
      await onchanged();
    }
    // Keep anything typed while it was saving.
    if (draft === typed) draft = null;
  }

  let dotsError: string | null = $state(null);
  let savingDots = $state(false);

  async function toggleDots(e: Event) {
    const box = e.currentTarget as HTMLInputElement;
    // As with Start with Windows.
    if (savingDots) {
      box.checked = !box.checked;
      return;
    }
    savingDots = true;
    dotsError = null;
    try {
      await setShowDots(box.checked);
    } catch (err) {
      dotsError = (err as CommandError).message;
      tellLost("Show dots under rotating widgets", dotsError);
    }
    await onchanged();
    box.checked = showDots;
    savingDots = false;
  }

  async function atBottom(command: () => Promise<void>) {
    bottomError = null;
    try {
      await command();
    } catch (err) {
      bottomError = (err as CommandError).message;
    }
  }
</script>

<!-- The user may come back from changing it in Windows. -->
<svelte:window
  onfocus={() => {
    if (autostartNote) void onchanged();
  }}
/>

<section class="app" aria-labelledby="app-title" bind:this={section}>
  <h2 id="app-title">Settings</h2>
  <div class="part" role="group" aria-labelledby="general-title">
    <h3 id="general-title">General</h3>
    <div class="card">
      <div class="row">
        <label for="autostart">Start with Windows</label>
        <input
          id="autostart"
          class="switch"
          type="checkbox"
          role="switch"
          checked={autostart}
          disabled={autostartNote !== null}
          aria-describedby={autostartNote ? "autostart-note" : undefined}
          aria-busy={busy}
          onchange={toggle}
        />
      </div>
      {#if autostartNote}<p id="autostart-note" class="muted">{NOTES[autostartNote]}</p>{/if}
      {#if error}<p class="field-error" role="alert">{error}</p>{/if}
      <div class="field">
        <label for="side">Position on the taskbar</label>
        <select
          id="side"
          class="input"
          value={picking ?? side}
          aria-invalid={sideError ? "true" : undefined}
          aria-describedby={sideError ? "side-error" : undefined}
          onchange={pickSide}
        >
          <option value="tray">Next to the tray</option>
          <option value="left">Left side (top on a vertical taskbar)</option>
        </select>
      </div>
      {#if sideError}<p id="side-error" class="field-error" role="alert">{sideError}</p>{/if}
      <div class="row">
        <label for="edge-offset">Extra space at the edge</label>
        <input
          id="edge-offset"
          class="input offset"
          type="text"
          inputmode="numeric"
          autocomplete="off"
          spellcheck="false"
          value={draft ?? String(edgeOffset)}
          aria-invalid={offsetError ? "true" : undefined}
          aria-describedby={offsetError ? "edge-offset-error" : undefined}
          oninput={(e) => (draft = e.currentTarget.value)}
          onblur={commitOffset}
          onkeydown={(e) => {
            if (e.key === "Enter") void commitOffset();
          }}
        />
      </div>
      {#if offsetError}<p id="edge-offset-error" class="field-error" role="alert">{offsetError}</p>{/if}
      <div class="row">
        <label for="show-dots">Show dots under rotating widgets</label>
        <input
          id="show-dots"
          class="switch"
          type="checkbox"
          role="switch"
          checked={showDots}
          aria-describedby={dotsError ? "show-dots-error" : undefined}
          aria-busy={savingDots}
          onchange={toggleDots}
        />
      </div>
      {#if dotsError}<p id="show-dots-error" class="field-error" role="alert">{dotsError}</p>{/if}
    </div>
  </div>
  <div class="part" role="group" aria-labelledby="updates-title">
    <h3 id="updates-title">{update ? "Updates" : "Version"}</h3>
    <div class="card">
      {#if update}
        <UpdateSection
          bind:this={updates}
          {checkUpdates}
          {autoUpdate}
          {update}
          {version}
          {onchanged}
          {onwhatsnew}
        />
      {:else}
        <div class="row">
          <span>{version ? `Version ${version}` : ""}</span>
          <button type="button" class="btn" data-whats-new onclick={onwhatsnew}>What's new</button>
        </div>
      {/if}
    </div>
  </div>
  <div class="card">
    <div class="buttons">
      <button type="button" class="btn" onclick={() => atBottom(openLogFolder)}>
        Open log folder
      </button>
      <button type="button" class="btn" onclick={() => atBottom(quitApp)}>
        Quit Perchbar
      </button>
    </div>
    {#if bottomError}
      <!-- It comes below the buttons, which can be the end of what is in view. -->
      <p class="field-error" role="alert" {@attach (p) => p.scrollIntoView?.({ block: "nearest" })}>
        {bottomError}
      </p>
    {/if}
  </div>
</section>

<style>
  .app {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 20px;
    max-width: 640px;
  }

  h2 {
    margin: 0;
    font-family: "Segoe UI Variable Display", "Segoe UI Variable", "Segoe UI", sans-serif;
    font-size: 28px;
    line-height: 36px;
    font-weight: 600;
  }

  h3 {
    margin: 0;
    font-size: 14px;
    line-height: 20px;
    font-weight: 600;
  }

  .part {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 8px;
  }

  .card {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 8px;
  }

  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    min-height: 32px;
  }

  /* The whole row takes the click. */
  .row label {
    display: flex;
    flex: 1;
    align-self: stretch;
    align-items: center;
  }

  .field {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 4px;
  }

  .buttons {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }

  .offset {
    width: 72px;
    text-align: right;
    font-variant-numeric: tabular-nums;
  }

  p {
    margin: 0;
  }
</style>
