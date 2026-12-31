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
    version: string;
    onchanged: () => Promise<void>;
    onwhatsnew: () => void;
  }

  let { checkUpdates, autoUpdate, update, version, onchanged, onwhatsnew }: Props = $props();

  // Why a button did not work, and why a switch could not be saved.
  let error: string | null = $state(null);
  let switchError: { which: "check" | "auto"; message: string } | null = $state(null);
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

  // A new version stands out, also while it downloads and installs; without
  // one the line stays quiet. Not so while an answer is being waited for.
  const tone = $derived(
    update.phase === "error" && !busy
      ? "field-error"
      : !(asking && !running) && ["available", "downloading", "installing"].includes(update.phase)
        ? "news"
        : "muted",
  );

  // What's new has the notes that came with the update. GitHub has them when
  // they are missing, and the installer when installing did not work.
  const offerNotes = $derived(
    line.actions.includes("notes") &&
      (update.failed === "install" || !(update.version && covers(update.notes, update.version))),
  );

  let section: HTMLElement | undefined = $state();
  let head: HTMLElement | undefined = $state();
  let buttonRow: HTMLElement | undefined = $state();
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

  // Their heights while something runs, so what is under the pointer stays.
  let held: { head: number; buttons: number } | null = $state(null);
  $effect.pre(() => {
    if (!busy) held = null;
    else if (!held && head && buttonRow) {
      held = { head: head.offsetHeight, buttons: buttonRow.offsetHeight };
    }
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
    // The card around this, with the version in it.
    (section?.closest("[role=group]") ?? section)?.scrollIntoView({ block: "nearest" });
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
      switchError = { which, message: (err as CommandError).message };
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

  async function openNotes() {
    error = null;
    try {
      await openReleaseNotes();
    } catch (err) {
      error = (err as CommandError).message;
    }
  }
</script>

<div class="update" bind:this={section}>
  <!-- A failure can be long: it gets the whole width. -->
  <div
    class="head"
    class:failed={update.phase === "error" && !busy}
    bind:this={head}
    style:min-height={held ? `${held.head}px` : undefined}
  >
    <div class="about">
      <span class="version">{version ? `Version ${version}` : ""}</span>
      <!-- Always there, so a change in it is read out. -->
      <div class="line">
        <p class={tone} aria-live="polite">{line.text}</p>
        {#if line.progress}<span class="muted">{line.progress}</span>{/if}
      </div>
    </div>
    <button type="button" class="btn news-button" data-whats-new onclick={onwhatsnew}>What's new</button>
  </div>
  <div
    class="buttons"
    bind:this={buttonRow}
    style:min-height={held ? `${held.buttons}px` : undefined}
  >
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
    {#if offerNotes}
      <button type="button" class="btn notes" onclick={openNotes}>Release notes</button>
    {/if}
  </div>
  {#if error}<p class="field-error" role="alert">{error}</p>{/if}
  <div class="row">
    <label for="check-updates">Check for updates daily</label>
    <input
      id="check-updates"
      class="switch"
      type="checkbox"
      role="switch"
      checked={checkUpdates}
      aria-describedby={switchError?.which === "check" ? "check-updates-error" : undefined}
      aria-busy={saving === "check"}
      onchange={(e) => toggle("check", e)}
    />
  </div>
  {#if switchError?.which === "check"}
    <p id="check-updates-error" class="field-error" role="alert">{switchError.message}</p>
  {/if}
  <div class="row">
    <label for="auto-update">Install updates automatically</label>
    <input
      id="auto-update"
      class="switch"
      type="checkbox"
      role="switch"
      checked={autoUpdate}
      disabled={!checkUpdates}
      aria-describedby={[
        checkUpdates ? "" : "auto-update-note",
        switchError?.which === "auto" ? "auto-update-error" : "",
      ]
        .join(" ")
        .trim() || undefined}
      aria-busy={saving === "auto"}
      onchange={(e) => toggle("auto", e)}
    />
  </div>
  {#if !checkUpdates}
    <p id="auto-update-note" class="muted">Turn on the daily check to use this.</p>
  {/if}
  {#if switchError?.which === "auto"}
    <p id="auto-update-error" class="field-error" role="alert">{switchError.message}</p>
  {/if}
</div>

<style>
  .update {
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

  .buttons {
    display: flex;
    flex-wrap: wrap;
    align-content: flex-start;
    gap: 8px;
  }

  /*
   * Check for updates keeps its own width in every state, so Install does not
   * appear where it was just clicked: that one takes the rest of the row.
   */
  .buttons .btn {
    flex: none;
  }

  .buttons .accent {
    flex: 1 1 auto;
  }

  .buttons .notes {
    flex: 1 0 100%;
  }

  /* The version with its status under it, and What's new beside them. */
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
  }

  /*
   * Room for two lines at all times, so a status does not move what is below.
   * With large text What's new goes under them.
   */
  .about {
    display: flex;
    flex: 1 1 11.5em;
    flex-direction: column;
    justify-content: center;
    min-width: 0;
    min-height: 2lh;
  }

  .news-button {
    margin-left: auto;
  }

  .line {
    display: flex;
    gap: 6px;
  }

  .head.failed {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
  }

  .failed .about {
    display: contents;
  }

  .failed .version {
    grid-area: 1 / 1;
  }

  .failed .news-button {
    grid-area: 1 / 2;
  }

  .failed .line {
    grid-area: 2 / 1 / auto / -1;
  }

  .news {
    font-weight: 600;
  }

  p {
    margin: 0;
    overflow-wrap: anywhere;
  }
</style>
