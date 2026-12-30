<script lang="ts">
  // Checking for a new version of Perchbar and installing it. Not shown in the
  // Store version.
  import {
    checkForUpdates,
    installUpdate,
    openReleaseNotes,
    setAutoUpdate,
    setCheckUpdates,
    type CommandError,
    type UpdateView,
  } from "../api";
  import { covers } from "./changelog";
  import { updateLine } from "./update";

  interface Props {
    checkUpdates: boolean;
    autoUpdate: boolean;
    update: UpdateView;
    onchanged: () => Promise<void>;
    onwhatsnew: () => void;
  }

  let { checkUpdates, autoUpdate, update, onchanged, onwhatsnew }: Props = $props();

  // Why a button did not work, and why a switch could not be saved.
  let error: string | null = $state(null);
  let switchError: string | null = $state(null);
  // The switch that is being saved.
  let saving: "check" | "auto" | null = $state(null);
  // What the user asked for here, until its answer is in `update`.
  let asking = $state(false);
  const running = $derived(["checking", "downloading", "installing"].includes(update.phase));
  const busy = $derived(asking || running);
  // An install starts with a check as well.
  const line = $derived(updateLine(busy && !running ? { ...update, phase: "checking" } : update));
  const installLabel = $derived(
    line.actions.includes("install")
      ? "Install"
      : line.actions.includes("retry")
        ? "Try again"
        : null,
  );

  let section: HTMLElement | undefined = $state();
  let button: HTMLButtonElement | undefined = $state();
  let installButton: HTMLButtonElement | undefined = $state();
  // The button that gets the focus once it can be used again.
  let focusLater: "check" | "install" | null = null;

  // Before the button is disabled or goes away, which drops its focus.
  $effect.pre(() => {
    if (!busy) return;
    const active = document.activeElement;
    if (button && active === button) focusLater = "check";
    else if (installButton && active === installButton) focusLater = "install";
  });

  $effect(() => {
    if (busy || !focusLater) return;
    const target = focusLater === "install" ? (installButton ?? button) : button;
    focusLater = null;
    // Not when the user went on to something else.
    if (document.activeElement === document.body) target?.focus();
  });

  /** Scrolls here and focuses the first button. */
  export function focus() {
    section?.scrollIntoView({ block: "nearest" });
    if (busy) focusLater = "check";
    else button?.focus();
  }

  async function toggle(which: "check" | "auto", e: Event) {
    const box = e.currentTarget as HTMLInputElement;
    // Not disabled while saving: that would drop keyboard focus.
    if (saving) {
      box.checked = !box.checked;
      return;
    }
    saving = which;
    switchError = null;
    try {
      await (which === "check" ? setCheckUpdates : setAutoUpdate)(box.checked);
    } catch (err) {
      switchError = (err as CommandError).message;
    }
    // Show what is saved now, whichever way it went.
    await onchanged();
    box.checked = which === "check" ? checkUpdates : autoUpdate;
    saving = null;
  }

  async function ask(command: () => Promise<void>) {
    if (busy) return;
    asking = true;
    error = null;
    try {
      await command();
    } catch (err) {
      error = (err as CommandError).message;
    }
    await onchanged();
    asking = false;
  }

  /**
   * In What's new, or on GitHub when the update came without its notes or could
   * not be installed: the installer can be downloaded there.
   */
  async function openNotes() {
    error = null;
    const failed = update.failed === "install";
    if (!failed && update.version && covers(update.notes, update.version)) {
      onwhatsnew();
      return;
    }
    try {
      await openReleaseNotes();
    } catch (err) {
      error = (err as CommandError).message;
    }
  }
</script>

<div class="update" role="group" aria-label="Updates" bind:this={section}>
  <!-- Always there, so a change in it is read out. -->
  <div class="line" class:empty={!line.text && !line.progress}>
    <p class={update.phase === "error" && !busy ? "field-error" : "muted"} aria-live="polite">
      {line.text}
    </p>
    {#if line.progress}<span class="muted">{line.progress}</span>{/if}
  </div>
  {#if error}<p class="field-error" role="alert">{error}</p>{/if}
  <div class="buttons">
    <button
      type="button"
      class="btn"
      bind:this={button}
      disabled={busy}
      onclick={() => ask(checkForUpdates)}
    >
      Check for updates
    </button>
    {#if installLabel}
      <button
        type="button"
        class="btn accent"
        bind:this={installButton}
        onclick={() => ask(installUpdate)}
      >
        {installLabel}
      </button>
    {/if}
    {#if line.actions.includes("notes")}
      <button type="button" class="btn subtle" onclick={openNotes}>Release notes</button>
    {/if}
  </div>
  <div class="row">
    <label for="check-updates">Check for updates daily</label>
    <input
      id="check-updates"
      class="switch"
      type="checkbox"
      role="switch"
      checked={checkUpdates}
      aria-busy={saving === "check"}
      onchange={(e) => toggle("check", e)}
    />
  </div>
  <div class="row">
    <label for="auto-update">Install updates automatically</label>
    <input
      id="auto-update"
      class="switch"
      type="checkbox"
      role="switch"
      checked={autoUpdate}
      disabled={!checkUpdates}
      aria-describedby={checkUpdates ? undefined : "auto-update-note"}
      aria-busy={saving === "auto"}
      onchange={(e) => toggle("auto", e)}
    />
  </div>
  {#if !checkUpdates}
    <p id="auto-update-note" class="muted">Turn on the daily check to use this.</p>
  {/if}
  {#if switchError}<p class="field-error" role="alert">{switchError}</p>{/if}
</div>

<style>
  .update {
    position: relative;
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 4px;
  }

  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    min-height: 32px;
  }

  .buttons {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }

  .line {
    display: flex;
    gap: 6px;
  }

  /* Takes no room, so no second gap between the version and the buttons. */
  .line.empty {
    position: absolute;
  }

  p {
    margin: 0;
    overflow-wrap: anywhere;
  }
</style>
