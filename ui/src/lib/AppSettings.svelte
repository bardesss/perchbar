<script lang="ts">
  // The "Perchbar" section: Start with Windows, the space next to the
  // tray, version, log folder.
  import { openLogFolder, setAutostart, setTrayOffset, type CommandError } from "../api";
  import { OFFSET_MAX, parseOffset } from "./offset";

  interface Props {
    autostart: boolean;
    trayOffset: number;
    version: string;
    onchanged: () => Promise<void>;
  }

  let { autostart, trayOffset, version, onchanged }: Props = $props();

  let error: string | null = $state(null);
  let busy = $state(false);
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
    }
    // Show what Windows has now, whichever way it went.
    await onchanged();
    box.checked = autostart;
    busy = false;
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
    if (dip !== trayOffset) {
      try {
        await setTrayOffset(dip);
      } catch (err) {
        offsetError = (err as CommandError).message;
        return;
      }
      await onchanged();
    }
    // Keep anything typed while it was saving.
    if (draft === typed) draft = null;
  }

  async function openFolder() {
    error = null;
    try {
      await openLogFolder();
    } catch (err) {
      error = (err as CommandError).message;
    }
  }
</script>

<section class="app" aria-labelledby="app-title">
  <h2 id="app-title">Perchbar</h2>
  <div class="row">
    <label for="autostart">Start with Windows</label>
    <input
      id="autostart"
      class="switch"
      type="checkbox"
      role="switch"
      checked={autostart}
      aria-busy={busy}
      onchange={toggle}
    />
  </div>
  {#if error}<p class="field-error" role="alert">{error}</p>{/if}
  <div class="row">
    <label for="tray-offset">Space next to the tray</label>
    <input
      id="tray-offset"
      class="input offset"
      type="text"
      inputmode="numeric"
      autocomplete="off"
      spellcheck="false"
      value={draft ?? String(trayOffset)}
      aria-invalid={offsetError ? "true" : undefined}
      aria-describedby={offsetError ? "tray-offset-hint tray-offset-error" : "tray-offset-hint"}
      oninput={(e) => (draft = e.currentTarget.value)}
      onblur={commitOffset}
      onkeydown={(e) => {
        if (e.key === "Enter") void commitOffset();
      }}
    />
  </div>
  <p id="tray-offset-hint" class="muted hint">
    Perchbar already makes room for other widgets. Only needed if one still overlaps.
  </p>
  {#if offsetError}<p id="tray-offset-error" class="field-error" role="alert">{offsetError}</p>{/if}
  <div class="row">
    <span class="muted">{version ? `Version ${version}` : ""}</span>
    <button type="button" class="btn subtle" onclick={openFolder}>Open log folder</button>
  </div>
</section>

<style>
  .app {
    display: grid;
    gap: 4px;
    padding: 12px;
    border-top: 1px solid var(--divider);
  }

  h2 {
    margin: 0 0 4px;
    font-size: 14px;
    line-height: 20px;
    font-weight: 600;
  }

  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    min-height: 32px;
  }

  .offset {
    width: 72px;
    text-align: right;
    font-variant-numeric: tabular-nums;
  }

  .hint {
    font-size: 12px;
    line-height: 16px;
  }

  p {
    margin: 0;
  }
</style>
