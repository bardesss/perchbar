<script lang="ts">
  // Checking for a new version of Perchbar. Not shown in the Store version.
  import {
    checkForUpdates,
    openReleaseNotes,
    setCheckUpdates,
    type CommandError,
    type UpdateView,
  } from "../api";
  import { covers } from "./changelog";
  import { updateLine } from "./update";

  interface Props {
    checkUpdates: boolean;
    update: UpdateView;
    onchanged: () => Promise<void>;
    onwhatsnew: () => void;
  }

  let { checkUpdates, update, onchanged, onwhatsnew }: Props = $props();

  let error: string | null = $state(null);
  let saving = $state(false);
  // The user's own check, until its answer is in `update`.
  let asking = $state(false);
  const checking = $derived(asking || update.phase === "checking");
  // Perchbar cannot install yet, and "Check for updates" is the way to try
  // again, so of the actions only the release notes get a button.
  const line = $derived(updateLine(checking ? { ...update, phase: "checking" } : update));

  let section: HTMLElement | undefined = $state();
  let button: HTMLButtonElement | undefined = $state();
  // The button gets the focus once it is enabled again.
  let focusLater = false;

  // Before the button is disabled, which drops its focus.
  $effect.pre(() => {
    if (checking && button && document.activeElement === button) focusLater = true;
  });

  $effect(() => {
    if (checking || !focusLater) return;
    focusLater = false;
    // Not when the user went on to something else.
    if (document.activeElement === document.body) button?.focus();
  });

  /** Scrolls here and focuses the first button. */
  export function focus() {
    section?.scrollIntoView({ block: "nearest" });
    if (checking) focusLater = true;
    else button?.focus();
  }

  async function toggle(e: Event) {
    const box = e.currentTarget as HTMLInputElement;
    // Not disabled while saving: that would drop keyboard focus.
    if (saving) {
      box.checked = !box.checked;
      return;
    }
    saving = true;
    error = null;
    try {
      await setCheckUpdates(box.checked);
    } catch (err) {
      error = (err as CommandError).message;
    }
    // Show what is saved now, whichever way it went.
    await onchanged();
    box.checked = checkUpdates;
    saving = false;
  }

  async function check() {
    if (checking) return;
    asking = true;
    error = null;
    try {
      await checkForUpdates();
    } catch (err) {
      error = (err as CommandError).message;
    }
    await onchanged();
    asking = false;
  }

  /** In What's new, or on GitHub when the update came without its notes. */
  async function openNotes() {
    error = null;
    if (update.version && covers(update.notes, update.version)) {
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
  <div class="row">
    <label for="check-updates">Check for updates daily</label>
    <input
      id="check-updates"
      class="switch"
      type="checkbox"
      role="switch"
      checked={checkUpdates}
      aria-busy={saving}
      onchange={toggle}
    />
  </div>
  <div class="buttons">
    <button type="button" class="btn" bind:this={button} disabled={checking} onclick={check}>
      Check for updates
    </button>
    {#if line.actions.includes("notes")}
      <button type="button" class="btn subtle" onclick={openNotes}>Release notes</button>
    {/if}
  </div>
  <!-- Always there, so a change in it is read out. -->
  <p class={update.phase === "error" && !checking ? "field-error" : "muted"} aria-live="polite">
    {line.text}
  </p>
  {#if error}<p class="field-error" role="alert">{error}</p>{/if}
</div>

<style>
  .update {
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

  p {
    margin: 0;
    overflow-wrap: anywhere;
  }
</style>
