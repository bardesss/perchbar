<script lang="ts">
  // The review of a widget folder the user picked: its permissions, or why it
  // cannot be installed. Nothing is installed before Install. Text from the
  // folder is untrusted and goes through text bindings only.
  import { installLocal, type CommandError, type FolderReport } from "../api";
  import { widgetMeta } from "./form";
  import { replaceNotice } from "./permissions";
  import PermissionReview from "./PermissionReview.svelte";

  interface Props {
    /** The folder under review; the dialog is open while there is one. */
    report: FolderReport | null;
    /** Refetches the state; resolves once the new state is in. */
    onchanged: () => Promise<void>;
    oninstalled: (id: string) => void;
    onclose: () => void;
  }

  let { report, onchanged, oninstalled, onclose }: Props = $props();

  let dialog: HTMLDialogElement | undefined = $state();
  let title: HTMLElement | undefined = $state();
  let error: string | null = $state(null);
  let busy = $state(false);

  $effect(() => {
    if (!dialog) return;
    if (report && !dialog.open) {
      error = null;
      dialog.showModal();
      // Not on Install: what the widget asks for comes before it.
      title?.focus();
    } else if (!report && dialog.open) {
      dialog.close();
    }
  });

  async function install() {
    if (!report) return;
    busy = true;
    error = null;
    try {
      const id = await installLocal(report.folder, report.permissions, report.replaces !== null);
      await onchanged();
      oninstalled(id);
    } catch (e) {
      error = (e as CommandError).message;
    } finally {
      busy = false;
    }
  }
</script>

<dialog bind:this={dialog} aria-labelledby="load-title" {onclose}>
  <h2 id="load-title" tabindex="-1" bind:this={title}>Load from folder</h2>
  {#if report}
    <div class="report">
      {#if report.name}
        <p class="name">{report.name}</p>
        {#if report.description}<p class="small">{report.description}</p>{/if}
        <p class="small">{widgetMeta(report)}</p>
      {/if}
      <p class="small folder">{report.folder}</p>
      <p class="small badge">Local: not reviewed</p>
      {#if report.errors.length > 0}
        <ul class="errors" role="alert">
          {#each report.errors as message, i (i)}
            <li class="field-error">{message}</li>
          {/each}
        </ul>
        <div class="footer">
          <button type="button" class="btn" onclick={onclose}>Close</button>
        </div>
      {:else}
        <PermissionReview
          permissions={report.permissions}
          notice={report.replaces ? replaceNotice(report.id, report.replaces) : undefined}
          confirmLabel={report.replaces ? "Replace and install" : "Install"}
          {busy}
          {error}
          onconfirm={install}
          oncancel={onclose}
        />
      {/if}
    </div>
  {/if}
</dialog>

<style>
  dialog {
    width: min(480px, calc(100vw - 48px));
    max-height: calc(100vh - 48px);
    padding: 24px;
    border: 1px solid var(--card-stroke);
    border-radius: var(--radius-large);
    background: var(--solid-bg);
    color: var(--text);
    box-shadow: 0 32px 64px rgb(0 0 0 / 0.19), 0 2px 21px rgb(0 0 0 / 0.15);
  }

  dialog::backdrop {
    background: rgb(0 0 0 / 0.3);
  }

  h2 {
    margin: 0 0 12px;
    font-size: 20px;
    line-height: 28px;
    font-weight: 600;
    /* It takes the focus, but does nothing. */
    outline: none;
    box-shadow: none;
  }

  .report {
    display: grid;
    gap: 8px;
  }

  .report p {
    margin: 0;
  }

  .name {
    font-weight: 600;
  }

  .small {
    color: var(--text-muted);
    font-size: 12px;
    line-height: 16px;
  }

  .folder {
    overflow-wrap: anywhere;
  }

  .badge {
    font-style: italic;
  }

  .errors {
    margin: 0;
    padding-left: 20px;
  }

  .footer {
    display: flex;
    justify-content: flex-end;
    margin-top: 8px;
  }
</style>
