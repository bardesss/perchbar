<script lang="ts">
  // A Remove button that asks first. The question takes the place of the
  // button, so the focus goes along: to Cancel, which a second Enter may
  // press, and back to the button afterwards.
  import { tick, type Snippet } from "svelte";

  interface Props {
    question: string;
    /** On the button, and on the one that confirms. */
    label: string;
    icon?: Snippet;
    busy: boolean;
    /** Resolves to false when it did not work. */
    onconfirm: () => Promise<boolean>;
  }

  let { question, label, icon, busy, onconfirm }: Props = $props();

  const id = $props.id();
  let asking = $state(false);
  let button: HTMLButtonElement | undefined = $state();
  let cancelButton: HTMLButtonElement | undefined = $state();

  async function ask() {
    asking = true;
    await tick();
    cancelButton?.focus();
  }

  async function close() {
    asking = false;
    await tick();
    button?.focus();
  }

  async function confirm() {
    if (!busy && !(await onconfirm())) await close();
  }
</script>

{#if asking}
  <span class="confirm" role="group" aria-labelledby={id}>
    <span {id}>{question}</span>
    <button type="button" class="btn accent" aria-disabled={busy || undefined} onclick={confirm}>{label}</button>
    <button type="button" class="btn" disabled={busy} bind:this={cancelButton} onclick={close}>Cancel</button>
  </span>
{:else}
  <button type="button" class="btn danger" bind:this={button} onclick={ask}>
    {@render icon?.()}
    {label}
  </button>
{/if}

<style>
  .confirm {
    display: inline-flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
</style>
