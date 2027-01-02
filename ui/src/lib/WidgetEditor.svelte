<script lang="ts">
  // Settings for one instance. The parent re-creates this per instance, so
  // drafts (typed but not saved) belong to the instance shown. A state
  // refresh updates the saved values but keeps every draft.
  import { tick, untrack } from "svelte";
  import {
    approvePermissions,
    getBatteryDevices,
    refreshNow,
    reloadWidget,
    removeInstance,
    removeWidget,
    setMaxWidth,
    updateSettings,
    type BatteryDevices,
    type CommandError,
    type InstanceView,
    type MissingLocalView,
    type SettingField as Field,
    type WidgetView,
  } from "../api";
  import {
    checkField,
    errorsByKey,
    parseMaxWidth,
    removeQuestion,
    saveErrorMessage,
    settingsPayload,
    statusLine,
    toFormModel,
    toWire,
    type FormValue,
  } from "./form";
  import BundledNote from "./BundledNote.svelte";
  import ConfirmRemove from "./ConfirmRemove.svelte";
  import ListField from "./ListField.svelte";
  import LogView from "./LogView.svelte";
  import { reviewIntro } from "./permissions";
  import PermissionReview from "./PermissionReview.svelte";
  import SecretField from "./SecretField.svelte";
  import SettingField from "./SettingField.svelte";
  import ShowSwitch from "./ShowSwitch.svelte";
  import { createSaver, type Slot } from "./saving";

  interface Props {
    instance: InstanceView;
    /** An instance as stored now, or undefined once it is gone. */
    current: (id: string) => InstanceView | undefined;
    widget: WidgetView | undefined;
    /** Set when the widget is a local one whose folder is missing. */
    missing?: MissingLocalView;
    label: string;
    /** Goes up on every state change. */
    changes: number;
    /** Refetches the state; resolves once the new state is in. */
    onchanged: () => Promise<void>;
    /** Puts this copy on the taskbar or takes it off. */
    onshow: (on: boolean) => Promise<void>;
    /** Adds another copy of the widget. */
    onadd: () => Promise<void>;
    /** It is gone; resolves once something else is shown. */
    onremoved: () => Promise<void>;
  }

  let { instance, current, widget, missing, label, changes, onchanged, onshow, onadd, onremoved }: Props = $props();

  // A save can wait until this page is gone, and `instance` is then another one.
  const own = untrack(() => instance.id);

  const fields = $derived(widget?.settings ?? []);
  const model = $derived(toFormModel(fields, instance.settings));
  // Setting state, keyed by setting key.
  let drafts: Record<string, FormValue> = $state({});
  let errors: Record<string, string> = $state({});
  let saved: Record<string, boolean> = $state({});
  // Maximum width state, apart from the settings so no setting key can
  // collide with it. The draft is the text typed; empty means automatic.
  let width: { draft: string | null; error: string | null; saved: boolean } = $state({
    draft: null,
    error: null,
    saved: false,
  });
  let notice: string | null = $state(null);
  let page: HTMLElement | undefined = $state();
  let busy = $state(false);
  let reviewError: string | null = $state(null);

  // Read again on every state change, which a device that comes or goes is too.
  const suggests = $derived(!widget?.blocked && fields.some((f) => f.suggest === "battery-devices"));
  let connected: BatteryDevices | null = $state(null);
  let asked = 0;

  $effect(() => {
    void changes;
    void instance.hidden;
    const mine = ++asked;
    if (!suggests) {
      connected = null;
      return;
    }
    // Without an answer the list still takes typed names.
    getBatteryDevices(own).then(
      (d) => mine === asked && (connected = d),
      () => mine === asked && (connected = null),
    );
  });

  function settingSlot(key: string): Slot {
    return {
      draft: () => (key in drafts ? drafts[key] : undefined),
      clearDraft: () => delete drafts[key],
      setError: (m) => (m === null ? delete errors[key] : (errors[key] = m)),
      setSaved: (on) => (saved[key] = on),
    };
  }

  const widthSlot: Slot = {
    draft: () => width.draft ?? undefined,
    clearDraft: () => (width.draft = null),
    setError: (m) => (width.error = m),
    setSaved: (on) => (width.saved = on),
  };

  // Saves run one at a time, so each sends the state the last one left.
  const { save } = createSaver(() => onchanged());

  function shown(key: string, fallback: FormValue): FormValue {
    return key in drafts ? drafts[key] : fallback;
  }

  function edit(field: Field, value: FormValue) {
    drafts[field.key] = value;
    saved[field.key] = false;
    const problem = checkField(field, value);
    if (problem) errors[field.key] = problem;
    else delete errors[field.key];
  }

  function commit(field: Field) {
    const key = field.key;
    if (!(key in drafts)) return;
    const value = drafts[key];
    const problem = checkField(field, value);
    if (problem) {
      errors[key] = problem;
      return;
    }
    const all = fields;
    save(
      `setting:${key}`,
      settingSlot(key),
      value,
      () =>
        updateSettings(own, settingsPayload(all, current(own)?.settings ?? {}, { [key]: toWire(field, value) })),
      (err) => {
        // Problems in other fields (a missing secret too) show there.
        for (const [k, message] of Object.entries(errorsByKey(err))) if (k !== "") errors[k] = message;
        errors[key] = saveErrorMessage(all, key, err);
      },
    );
  }

  const savedWidth = $derived(instance.maxWidth === null ? "" : String(instance.maxWidth));

  function editWidth(raw: string) {
    width.draft = raw;
    width.saved = false;
    width.error = parseMaxWidth(raw).error;
  }

  function commitWidth() {
    if (width.draft === null) return;
    const raw = width.draft;
    const { value, error } = parseMaxWidth(raw);
    if (error) {
      width.error = error;
      return;
    }
    save(
      "maxWidth",
      widthSlot,
      raw,
      () => setMaxWidth(own, value),
      (err) => (width.error = err.message),
    );
  }

  function addAnother(e: MouseEvent) {
    // The page of the new copy has the same button in the same place.
    if (e.detail < 2) void onadd();
  }

  async function refresh() {
    notice = null;
    try {
      await refreshNow(instance.id);
    } catch (e) {
      notice = (e as CommandError).message;
    }
  }

  /** False when it did not work. */
  async function remove(): Promise<boolean> {
    busy = true;
    notice = null;
    try {
      await removeInstance(instance.id);
      await onremoved();
      return true;
    } catch (e) {
      notice = (e as CommandError).message;
      return false;
    } finally {
      busy = false;
    }
  }

  /** Lets a widget whose permissions grew run with them. */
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

  /** Reads a local widget's folder again. */
  async function reload() {
    if (!widget || busy) return;
    busy = true;
    notice = null;
    try {
      await reloadWidget(widget.id);
      await onchanged();
    } catch (e) {
      notice = (e as CommandError).message;
    } finally {
      busy = false;
    }
  }

  /**
   * Removes a local widget and all its instances; the folder stays. False when
   * that did not work.
   */
  async function uninstall(): Promise<boolean> {
    const id = widget?.id ?? missing?.id;
    if (!id) return false;
    busy = true;
    notice = null;
    try {
      await removeWidget(id);
      await onremoved();
      return true;
    } catch (e) {
      notice = (e as CommandError).message;
      return false;
    } finally {
      busy = false;
    }
  }

  const status = $derived(statusLine(instance));
  const bundled = $derived(widget?.bundled ?? missing?.bundled);
</script>

<article class="editor" aria-labelledby="editor-title" bind:this={page}>
  <header>
    <h2 id="editor-title">{label}</h2>
    {#if widget?.description}<p class="muted">{widget.description}</p>{/if}
    {#if status}
      <p class="status" class:error={instance.status.state === "error" || instance.status.state === "blocked"}>
        {status}
      </p>
    {/if}
  </header>

  {#if notice}<p class="notice field-error" role="alert">{notice}</p>{/if}

  {#if widget?.local}
    <p class="local muted">
      <span class="badge">Local: not reviewed</span>
      {#if widget.folder}<span class="folder">{widget.folder}</span>{/if}
    </p>
  {/if}

  {#if bundled}<BundledNote id={widget?.id ?? missing?.id ?? ""} {bundled} />{/if}

  {#if widget?.blocked}
    <section class="card" aria-label="Permission review">
      <PermissionReview
        permissions={widget.added}
        all={widget.permissions}
        intro={reviewIntro(widget.name, widget.firstReview)}
        confirmLabel="Allow"
        {busy}
        error={reviewError}
        onconfirm={allow}
      />
    </section>
  {/if}

  <ShowSwitch on={!instance.hidden} onswitch={onshow} />

  {#if !widget && missing}
    <p class="card muted">
      This widget was loaded from a folder that is missing or cannot be loaded:
      <span class="folder">{missing.folder}</span>
      Load the folder again from its new place, or remove the widget.
    </p>
  {:else if !widget}
    <p class="card muted">This widget is not installed, so its settings cannot be shown.</p>
  {:else if fields.length > 0}
    <section class="card form" aria-label="Settings">
      {#each model as f, i (f.key)}
        {@const field = fields[i]}
        {#if f.kind === "secret"}
          <SecretField
            instanceId={instance.id}
            {field}
            isSet={instance.secretsSet.includes(f.key)}
            unreadable={instance.secretsUnreadable}
            error={errors[f.key] ?? null}
            onsaved={() => delete errors[f.key]}
            {onchanged}
          />
        {:else if f.kind === "list"}
          <ListField
            field={f}
            value={shown(f.key, f.value) as string[]}
            error={errors[f.key] ?? null}
            saved={saved[f.key] ?? false}
            connected={field.suggest === "battery-devices" ? connected : null}
            oninput={(v) => edit(field, v)}
            oncommit={() => commit(field)}
          />
        {:else}
          <SettingField
            field={f}
            value={shown(f.key, f.value)}
            error={errors[f.key] ?? null}
            saved={saved[f.key] ?? false}
            oninput={(v) => edit(field, v)}
            oncommit={() => commit(field)}
          />
        {/if}
      {/each}
    </section>
  {/if}

  <section class="card form" aria-label="Layout">
    <div class="field">
      <label for="max-width">Maximum width</label>
      <span id="max-width-hint" class="hint muted">Pixels, 40 to 600. Leave empty for automatic.</span>
      <input
        id="max-width"
        class="input width"
        type="text"
        inputmode="numeric"
        autocomplete="off"
        placeholder="Automatic"
        value={width.draft ?? savedWidth}
        aria-invalid={width.error ? "true" : undefined}
        aria-describedby="max-width-hint max-width-msg"
        oninput={(e) => editWidth((e.currentTarget as HTMLInputElement).value)}
        onblur={commitWidth}
        onkeydown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            commitWidth();
          }
        }}
      />
      <span id="max-width-msg" class="msg" aria-live="polite">
        {#if width.error}
          <span class="field-error">{width.error}</span>
        {:else if width.saved}
          <span class="field-saved">Saved</span>
        {/if}
      </span>
    </div>
  </section>

  <div class="actions">
    {#if widget}
      <button type="button" class="btn" onclick={refresh}>
        <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M13 8a5 5 0 1 1-1.5-3.5M13 2.5v3h-3" /></svg>
        Refresh now
      </button>
    {/if}
    {#if widget}
      <button type="button" class="btn" disabled={widget.blocked !== null} onclick={addAnother}>
        Add another
      </button>
    {/if}
    {#if widget?.local}
      <button type="button" class="btn" aria-disabled={busy || undefined} onclick={reload}>Reload</button>
    {/if}
    <ConfirmRemove question={`Remove ${label} and its settings?`} label="Remove" {busy} onconfirm={remove}>
      {#snippet icon()}
        <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3 4.5h10M6.5 4.5V3h3v1.5M4.5 4.5l.5 8.5h6l.5-8.5" /></svg>
      {/snippet}
    </ConfirmRemove>
    {#if widget?.local || missing}
      <ConfirmRemove
        question={removeQuestion(`${widget?.name ?? missing?.id} with all its copies and their settings`, widget?.afterRemove ?? missing?.afterRemove)}
        label="Remove widget"
        {busy}
        onconfirm={uninstall}
      />
    {/if}
  </div>

  <LogView instanceId={instance.id} {changes} />
</article>

<style>
  .editor {
    display: grid;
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

  header p {
    margin: 0;
  }

  .status {
    color: var(--text-muted);
    font-size: 12px;
  }

  .status.error {
    color: var(--danger);
  }

  .notice {
    margin: 0;
  }

  .local {
    margin: 0;
    display: grid;
    gap: 2px;
    font-size: 12px;
    line-height: 16px;
  }

  .badge {
    font-style: italic;
  }

  .folder {
    overflow-wrap: anywhere;
  }

  .form {
    display: grid;
    gap: 16px;
  }

  .field {
    display: grid;
    gap: 4px;
  }

  .hint {
    font-size: 12px;
    line-height: 16px;
    margin-top: -4px;
  }

  .width {
    width: 160px;
  }

  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
</style>
