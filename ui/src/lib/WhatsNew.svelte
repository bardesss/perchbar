<script lang="ts">
  // What changed in each version of Perchbar, and in an update that is ready.
  import { onMount } from "svelte";
  import changelog from "../../../CHANGELOG.md?raw";
  import { releasesToShow } from "./changelog";

  interface Props {
    version: string;
    /** The newer version and its notes, while an update is known. */
    found: string | null;
    notes: string | null;
    /** Whether the title gets the focus. */
    takeFocus: () => boolean;
    onback: () => void;
  }

  let { version, found, notes, takeFocus, onback }: Props = $props();

  const releases = $derived(releasesToShow(changelog, version, found, notes));

  let title: HTMLElement | undefined = $state();
  // The keyboard and screen readers go on from here.
  onMount(() => {
    if (takeFocus()) title?.focus();
  });
</script>

<div class="news">
  <button type="button" class="btn back" onclick={onback}>
    <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M10 3L5 8l5 5" /></svg>
    Back
  </button>
  <h2 tabindex="-1" bind:this={title}>What's new</h2>
  <!-- No keys: the notes come from outside and could repeat a version. -->
  {#each releases as release}
    <section>
      <header>
        <h3>{release.version}</h3>
        <span class="muted">{release.date}</span>
        {#if release.status}
          <span class={["status", release.status]}>
            {release.status === "installed" ? "Installed" : "Available"}
          </span>
        {/if}
      </header>
      {#each release.sections as section}
        <h4>{section.kind}</h4>
        <ul>
          {#each section.items as item}
            <li>
              {#each item as part}
                {#if part.style === "bold"}<strong>{part.text}</strong>
                {:else if part.style === "code"}<code>{part.text}</code>
                {:else}{part.text}{/if}
              {/each}
            </li>
          {/each}
        </ul>
      {/each}
    </section>
  {:else}
    <p class="muted">No release notes.</p>
  {/each}
</div>

<style>
  .news {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 24px;
    max-width: 640px;
    overflow-wrap: anywhere;
  }

  .back {
    justify-self: start;
    margin-bottom: -8px;
  }

  h2 {
    margin: 0;
    font-family: "Segoe UI Variable Display", "Segoe UI Variable", "Segoe UI", sans-serif;
    font-size: 28px;
    line-height: 36px;
    font-weight: 600;
    /* It takes the focus, but does nothing. */
    outline: none;
    box-shadow: none;
  }

  header {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 4px 12px;
  }

  h3 {
    margin: 0;
    font-size: 20px;
    line-height: 28px;
    font-weight: 600;
  }

  .status {
    padding: 0 8px;
    border: 1px solid var(--control-strong);
    border-radius: var(--radius);
    font-size: 12px;
    line-height: 18px;
  }

  .available {
    border-color: var(--accent);
    background: var(--accent);
    color: var(--text-on-accent);
  }

  /* As the accent button in theme.css. */
  @media (forced-colors: active) {
    .available {
      forced-color-adjust: none;
    }
  }

  h4 {
    margin: 12px 0 4px;
    font-size: 14px;
    line-height: 20px;
    font-weight: 600;
  }

  ul {
    margin: 0;
    padding-left: 20px;
  }

  li {
    line-height: 20px;
  }

  li + li {
    margin-top: 4px;
  }

  p {
    margin: 0;
  }
</style>
