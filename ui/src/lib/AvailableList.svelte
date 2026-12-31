<script lang="ts">
  // "Available widgets": everything that is not on the taskbar. A widget's own
  // text is untrusted and goes through text bindings only.
  import type { StateView } from "../api";
  import { availableRows, type AvailableRow } from "./available";
  import ListRow from "./ListRow.svelte";
  import type { Page } from "./page";

  interface Props {
    view: StateView;
    labels: Record<string, string>;
    page: Page | null;
    onselect: (page: Page) => void;
    /** Puts it on the taskbar. */
    onshow: (row: AvailableRow) => Promise<void>;
  }

  let { view, labels, page, onselect, onshow }: Props = $props();

  const rows = $derived(
    availableRows(view, labels).map((row) => {
      const widgetId =
        row.kind === "instance" ? view.instances.find((i) => i.id === row.id)?.widget : row.id;
      const widget = view.widgets.find((w) => w.id === widgetId);
      const missing = !widget && view.missingLocal.some((m) => m.id === widgetId);
      const target: Page = row.kind === "instance" ? { kind: "item", id: row.id } : { kind: row.kind, id: row.id };
      return {
        row,
        target,
        name: row.kind === "instance" ? (labels[row.id] ?? row.id) : (widget?.name ?? row.id),
        line: widget
          ? (widget.blocked ?? widget.description)
          : missing
            ? "Its folder is missing"
            : "Not installed",
        attention: !widget || widget.blocked !== null,
        // A copy was allowed on the taskbar before; it waits there as well.
        locked: row.kind === "missing" || (row.kind === "widget" && !!widget?.blocked),
        selected: page !== null && "id" in page && page.kind === target.kind && page.id === row.id,
      };
    }),
  );
</script>

{#if rows.length === 0}
  <p class="empty muted">Every widget is on your taskbar.</p>
{:else}
  <ul aria-label="Available widgets">
    {#each rows as r (`${r.row.kind}:${r.row.id}`)}
      <li>
        <ListRow
          id={r.row.id}
          name={r.name}
          line={r.line}
          attention={r.attention}
          selected={r.selected}
          on={false}
          locked={r.locked}
          onselect={() => onselect(r.target)}
          onswitch={() => onshow(r.row)}
        />
      </li>
    {/each}
  </ul>
{/if}

<style>
  ul {
    list-style: none;
    display: grid;
    gap: 4px;
    margin: 0;
    padding: 0 0 8px;
  }

  .empty {
    margin: 0;
    padding: 8px 12px;
  }
</style>
