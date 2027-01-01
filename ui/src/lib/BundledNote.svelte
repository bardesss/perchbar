<script lang="ts">
  // On the page of someone's own widget: Perchbar has one with the same id.
  // The id comes from a widget folder: text bindings only.
  interface Props {
    id: string;
    /** The name of the widget of Perchbar. */
    bundled: string;
  }

  let { id, bundled }: Props = $props();
</script>

<p class="card note">
  Perchbar also has a widget with the id {id}: {bundled}. Yours goes first. To use the one of Perchbar, remove yours
  here. Your folder stays. To use both, change the id in its widget.json after that, and load it again.
</p>

<style>
  .note {
    margin: 0;
    overflow-wrap: anywhere;
  }
</style>
