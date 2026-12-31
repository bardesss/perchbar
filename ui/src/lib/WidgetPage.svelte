<script lang="ts">
  // The page of a widget without copies: what it is, the review when it waits
  // for one, and for a local widget the way to remove it. Text from a widget
  // folder is untrusted and goes through text bindings only.
  import { tick } from "svelte";
  import {
    approvePermissions,
    removeWidget,
    type CommandError,
    type MissingLocalView,
    type WidgetView,
  } from "../api";
  import { widgetMeta } from "./form";
  import { reviewIntro } from "./permissions";
  import PermissionReview from "./PermissionReview.svelte";
  import ShowSwitch from "./ShowSwitch.svelte";

  interface Props {
    widget?: WidgetView;
    /** Set when it is a local widget whose folder is missing. */
    missing?: MissingLocalView;
    /** Refetches the state; resolves once the new state is in. */
    onchanged: () => Promise<void>;
    /** Puts a copy on the taskbar. */
    onadd: () => Promise<void>;
  }

  let { widget, missing, onchanged, onadd }: Props = $props();

  const name = $derived(widget?.name ?? missing?.id ?? "");
  const meta = $derived(widget ? widgetMeta(widget) : "");

  let page: HTMLElement | undefined = $state();
  let busy = $state(false);
  let error: string | null = $state(null);
  let reviewError: string | null = $state(null);
  let confirmRemove = $state(false);

  async function allow() {
    if (!widget) return;
    busy = true;
    reviewError = null;
    try {
      await approvePermissions(widget.id, widget.permissions);
      await onchanged();
      await tick();
      // The review and its button are gone; the switch is what comes next.
      page?.querySelector<HTMLElement>("[data-page-switch]")?.focus();
    } catch (e) {
      reviewError = (e as CommandError).message;
    } finally {
      busy = false;
    }
  }

  /** Forgets a local widget; its folder stays. */
  async function remove() {
    const id = widget?.id ?? missing?.id;
    if (!id) return;
    busy = true;
    error = null;
    try {
      await removeWidget(id);
      await onchanged();
    } catch (e) {
      error = (e as CommandError).message;
      confirmRemove = false;
    } finally {
      busy = false;
    }
  }
</script>

<article class="page" aria-labelledby="widget-title" bind:this={page}>
  <header>
    <h2 id="widget-title">{name}</h2>
    {#if widget?.description}<p class="muted">{widget.description}</p>{/if}
    {#if meta}<p class="small muted">{meta}</p>{/if}
  </header>

  {#if error}<p class="field-error" role="alert">{error}</p>{/if}

  {#if widget?.local}
    <p class="local small muted">
      <span class="badge">Local: not reviewed</span>
      {#if widget.folder}<span class="folder">{widget.folder}</span>{/if}
    </p>
  {/if}

  {#if widget?.blocked}
    <section class="card" aria-label="Permission review">
      <PermissionReview
        permissions={widget.added}
        intro={reviewIntro(widget.name, widget.firstReview)}
        confirmLabel="Allow"
        {busy}
        error={reviewError}
        onconfirm={allow}
      />
    </section>
  {/if}

  {#if widget}
    <ShowSwitch on={false} locked={widget.blocked !== null} onswitch={onadd} />
  {:else if missing}
    <p class="card muted">
      This widget was loaded from a folder that is missing or cannot be loaded:
      <span class="folder">{missing.folder}</span>
      Load the folder again from its new place, or remove the widget.
    </p>
  {/if}

  {#if widget?.local || missing}
    <div class="actions">
      {#if confirmRemove}
        <span class="confirm" role="group" aria-label="Confirm widget removal">
          <span>Remove {name}? The folder stays.</span>
          <button type="button" class="btn accent" disabled={busy} onclick={remove}>Remove widget</button>
          <button type="button" class="btn" disabled={busy} onclick={() => (confirmRemove = false)}>Cancel</button>
        </span>
      {:else}
        <button type="button" class="btn danger" onclick={() => (confirmRemove = true)}>Remove widget</button>
      {/if}
    </div>
  {/if}
</article>

<style>
  .page {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 16px;
    align-content: start;
  }

  header {
    display: grid;
    gap: 2px;
  }

  h2 {
    margin: 0;
    font-family: "Segoe UI Variable Display", "Segoe UI Variable", "Segoe UI", sans-serif;
    font-size: 28px;
    line-height: 36px;
    font-weight: 600;
    overflow-wrap: anywhere;
  }

  p {
    margin: 0;
  }

  .small {
    font-size: 12px;
    line-height: 16px;
  }

  .local {
    display: grid;
    gap: 2px;
  }

  .badge {
    font-style: italic;
  }

  .folder {
    overflow-wrap: anywhere;
  }

  .confirm {
    display: inline-flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
</style>
