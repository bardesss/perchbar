<script lang="ts">
  // "Show on the taskbar" on the page of a widget.
  interface Props {
    on: boolean;
    locked?: boolean;
    /** Resolves once the state shows what came of it. */
    onswitch: (on: boolean) => Promise<void>;
  }

  let { on, locked = false, onswitch }: Props = $props();

  async function toggle(e: Event) {
    const box = e.currentTarget as HTMLInputElement;
    await onswitch(box.checked);
    if (box.isConnected) box.checked = on;
  }
</script>

<div class="card show">
  <label for="show">Show on the taskbar</label>
  <input
    id="show"
    class="switch"
    type="checkbox"
    role="switch"
    data-page-switch
    checked={on}
    disabled={locked}
    onchange={toggle}
  />
</div>

<style>
  .show {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding-block: 8px;
  }

  /* The whole row takes the click. */
  label {
    flex: 1;
    padding-block: 6px;
  }
</style>
