<script lang="ts">
  // One widget in the sidebar: its name with a line under it, and the switch
  // that puts it on the taskbar or takes it off. Names and lines can come from
  // a widget folder: text bindings only.
  interface Props {
    /** What the switch is for; App finds it by this after it changed lists. */
    id: string;
    name: string;
    line: string;
    /** The line is something the user has to look at. */
    attention?: boolean;
    selected: boolean;
    nested?: boolean;
    on: boolean;
    /** Not from here: a widget that may not run yet, or has no folder. */
    locked?: boolean;
    onselect: () => void;
    /** Resolves once the lists show what came of it. */
    onswitch: (on: boolean) => Promise<void>;
  }

  let {
    id,
    name,
    line,
    attention = false,
    selected,
    nested = false,
    on,
    locked = false,
    onselect,
    onswitch,
  }: Props = $props();

  const lineId = $props.id();

  async function toggle(e: Event) {
    const box = e.currentTarget as HTMLInputElement;
    await onswitch(box.checked);
    // Still in this list, so it did not work.
    if (box.isConnected) box.checked = on;
  }
</script>

<div class={["row", { nested, selected }]}>
  <button type="button" class="select" aria-current={selected ? "true" : undefined} onclick={onselect}>
    <span class="name">{name}</span>
    <span id={lineId} class={["line", { attention }]}>{line || "\u00a0"}</span>
  </button>
  <input
    class="switch"
    type="checkbox"
    role="switch"
    data-switch={id}
    checked={on}
    disabled={locked}
    onclick={(e) => {
      // The row under the pointer is another one by the second click.
      if (e.detail > 1) e.preventDefault();
    }}
    aria-label={`Show ${name} on the taskbar`}
    aria-describedby={locked ? lineId : undefined}
    onchange={toggle}
  />
</div>

<style>
  .row {
    position: relative;
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 8px;
    padding-right: 8px;
    border-radius: var(--radius);
  }

  .row:hover {
    background: var(--subtle-hover);
  }

  .row.selected {
    background: var(--selected);
  }

  /* Windows 11 selection pill. */
  .row.selected::before {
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

  .row.nested {
    margin-left: 16px;
  }

  .select {
    flex: 1;
    min-width: 0;
    display: grid;
    padding: 6px 12px;
    border: none;
    border-radius: var(--radius);
    background: transparent;
    text-align: left;
    cursor: default;
  }

  .name,
  .line {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .line {
    color: var(--text-muted);
    font-size: 12px;
    line-height: 16px;
  }

  .line.attention {
    color: var(--danger);
  }
</style>
