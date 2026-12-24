<script lang="ts">
  import { onMount } from "svelte";
  import { listModels, downloadModel, cancelDownload, selectModel, setPictureModel, DOWNLOAD_CANCELLED } from "../api";
  import type { ModelInfo } from "../types";
  import { formatBytes } from "../format";
  import Icon from "./Icon.svelte";

  let models = $state<ModelInfo[]>([]);
  let loading = $state(true);
  let error = $state("");
  const chat = $derived(models.filter((m) => m.type === "chat"));
  const embed = $derived(models.filter((m) => m.type === "embed"));
  const vision = $derived(models.filter((m) => m.type === "vision"));

  async function refresh() {
    models = await listModels();
  }

  onMount(async () => {
    await refresh();
    loading = false;
  });

  /** How far each download under way has got (0..1), by model id. Kept apart
   *  from `models`, which is fetched afresh whenever something changes. */
  let progress = $state<Record<string, number>>({});

  /** Download a model. Resolves to whether it is now installed; a failure is
   *  shown, a download the user stopped is not one. */
  async function onDownload(m: ModelInfo): Promise<boolean> {
    error = "";
    progress[m.id] = 0;
    try {
      await downloadModel(m.id, (p) => (progress[m.id] = p));
      return true;
    } catch (e) {
      if (String(e) !== DOWNLOAD_CANCELLED) error = `${m.name} could not be downloaded: ${e}`;
      return false;
    } finally {
      delete progress[m.id];
      await refresh();
    }
  }
  async function onSelect(m: ModelInfo): Promise<boolean> {
    error = "";
    try {
      await selectModel(m.id);
      return true;
    } catch (e) {
      error = String(e);
      return false;
    } finally {
      await refresh();
    }
  }

  // Recommended setup: one button for a new user. For each kind of model
  // Loft cannot work without (chat, embedding) that has none in use yet, it
  // downloads the catalog's recommended one and switches it on. A kind that
  // already has a model in use is left alone, so nothing the user chose is
  // changed and no folder is re-indexed.
  const toSetUp = $derived(
    [chat, embed]
      .filter((kind) => !kind.some((m) => m.installed && m.selected))
      .map((kind) => kind.find((m) => m.recommended))
      .filter((m): m is ModelInfo => !!m)
      // The small one first: searching works while the chat model arrives.
      .sort((a, b) => a.sizeBytes - b.sizeBytes),
  );
  /** The models of a setup under way, as they were when it began. */
  let setup = $state<ModelInfo[] | null>(null);
  let stopping = false;
  const isInstalled = (id: string) => models.some((m) => m.id === id && m.installed);
  const bytesLeft = (list: ModelInfo[]) => list.filter((m) => !isInstalled(m.id)).reduce((n, m) => n + m.sizeBytes, 0);
  /** How much of the setup's download has arrived, 0..1. */
  const setupProgress = $derived.by(() => {
    if (!setup) return 0;
    const all = setup.filter((m) => !m.installed);
    const total = all.reduce((n, m) => n + m.sizeBytes, 0);
    const got = all.reduce((n, m) => n + m.sizeBytes * (isInstalled(m.id) ? 1 : (progress[m.id] ?? 0)), 0);
    return total ? got / total : 1;
  });
  const setupNow = $derived(setup?.find((m) => progress[m.id] != null) ?? null);

  async function setUpRecommended() {
    if (setup || !toSetUp.length) return;
    const plan = [...toSetUp];
    setup = plan;
    stopping = false;
    try {
      for (const m of plan) {
        if (!isInstalled(m.id) && !(await onDownload(m))) return;
        if (stopping || !(await onSelect(m))) return;
      }
    } finally {
      setup = null;
    }
  }

  /** Stop the setup. What has been downloaded so far is kept. */
  function cancelSetup() {
    stopping = true;
    for (const m of setup ?? []) if (progress[m.id] != null) void cancelDownload(m.id);
  }

  async function onPictures(id: string | null) {
    error = "";
    try {
      await setPictureModel(id);
    } catch (e) {
      error = String(e);
    }
    await refresh();
  }

</script>

<div class="models">
  {#if loading}
    <div class="muted">Loading…</div>
  {:else}
    {#if setup || toSetUp.length}
      {@const list = setup ?? toSetUp}
      <div class="setup card">
        <div class="model-main">
          <div class="name">Recommended setup</div>
          {#if setup}
            <div class="meta">
              {setupNow ? `Downloading ${setupNow.name}…` : "Starting…"}
              {Math.round(setupProgress * 100)}%
            </div>
            <div class="progress"><div style="width:{setupProgress * 100}%"></div></div>
          {:else}
            <div class="meta">
              {list.map((m) => m.name).join(" and ")}{bytesLeft(list) ? ` · ${formatBytes(bytesLeft(list))} to download` : ""}.
              {list.length > 1 ? "Both are" : "It is"} switched on when {list.length > 1 ? "they arrive" : "it arrives"}.
            </div>
          {/if}
        </div>
        <div class="model-action">
          {#if setup}
            <button class="use off" onclick={cancelSetup} title="Stop. What has been downloaded is kept, and setup carries on from there next time.">Cancel</button>
          {:else}
            <button class="dl go" onclick={setUpRecommended}><Icon name="download" size={13} stroke={2.2} />Set up</button>
          {/if}
        </div>
      </div>
    {/if}
    {#if error}<div class="hint error" role="alert">{error}</div>{/if}

    <div class="section-label">Chat model</div>
    {#each chat as m (m.id)}
      {@render row(m)}
    {/each}

    <div class="section-label embed-label">Embedding model</div>
    <div class="hint">Used to search your files. Changing it re-indexes your folders.</div>
    {#each embed as m (m.id)}
      {@render row(m)}
    {/each}

    {#if vision.length}
      <div class="section-label embed-label">Picture descriptions <span class="optional">optional</span></div>
      <div class="hint">
        Describes each picture so it can be found by what it shows, not only by the text on it.
        Descriptions are short and approximate. Pictures are read again when this changes.
      </div>
      {#each vision as m (m.id)}
        <div class="model card" class:selected={m.selected}>
          <div class="model-main">
            <div class="name">{m.name}</div>
            <div class="meta">{m.params} · {m.quant} · {formatBytes(m.sizeBytes)}</div>
            {#if progress[m.id] != null}
              <div class="progress"><div style="width:{progress[m.id] * 100}%"></div></div>
            {/if}
          </div>
          <div class="model-action">
            {#if progress[m.id] != null}
              {@render downloading(m)}
            {:else if !m.installed}
              <button class="dl" onclick={() => onDownload(m)}><Icon name="download" size={13} stroke={2.2} />Download</button>
            {:else if m.selected}
              <span class="active"><Icon name="check" size={13} stroke={2.6} />On</span>
              <button class="use off" onclick={() => onPictures(null)} title="Stop describing pictures; they stay findable by the text on them">Turn off</button>
            {:else}
              <button class="use" onclick={() => onPictures(m.id)} title="Describe pictures with this model when folders are indexed">Turn on</button>
            {/if}
          </div>
        </div>
      {/each}
    {/if}
  {/if}
</div>

{#snippet row(m: ModelInfo)}
  <div class="model card" class:selected={m.selected}>
    <div class="model-main">
      <div class="name">{m.name}{#if m.recommended}<span class="optional">recommended</span>{/if}</div>
      <div class="meta">{m.params} · {m.quant} · {formatBytes(m.sizeBytes)} · {m.ctx.toLocaleString()} ctx</div>
      {#if progress[m.id] != null}
        <div class="progress"><div style="width:{progress[m.id] * 100}%"></div></div>
      {/if}
    </div>
    <div class="model-action">
      {#if progress[m.id] != null}
        {@render downloading(m)}
      {:else if !m.installed}
        <button class="dl" onclick={() => onDownload(m)}><Icon name="download" size={13} stroke={2.2} />Download</button>
      {:else if m.selected}
        <span class="active"><Icon name="check" size={13} stroke={2.6} />Active</span>
      {:else}
        <button class="use" onclick={() => onSelect(m)}>Use</button>
      {/if}
    </div>
  </div>
{/snippet}

{#snippet downloading(m: ModelInfo)}
  <span class="pct">{Math.round(progress[m.id] * 100)}%</span>
  <button class="stop-dl" onclick={() => cancelDownload(m.id)} aria-label="Stop downloading {m.name}" title="Stop this download. What has arrived is kept.">
    <Icon name="x" size={12} stroke={2.4} />
  </button>
{/snippet}

<style>
  .models {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .muted {
    color: var(--text-faint);
    font-size: 13px;
  }
  .section-label {
    margin: 4px 0 0 2px;
  }
  .embed-label {
    margin-top: 12px;
  }
  .hint {
    font-size: 11.5px;
    color: var(--text-faint);
    margin: -3px 0 1px 2px;
  }
  .optional {
    margin-left: 6px;
    font-size: 9.5px;
    letter-spacing: 0.6px;
    color: var(--text-faint);
    border: 1px solid var(--notch-border);
    border-radius: 5px;
    padding: 1px 5px;
  }
  .hint {
    line-height: 1.4;
  }
  .hint.error {
    color: var(--warn);
  }
  .model-action {
    display: flex;
    align-items: center;
    gap: 8px;
    flex: none;
  }
  .use.off {
    font-weight: 500;
    color: var(--text-dim);
  }
  .model {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 11px 12px 11px 14px;
    transition:
      background 0.15s ease,
      border-color 0.15s ease;
  }
  .model.selected {
    border-color: color-mix(in srgb, var(--accent) 55%, transparent);
    background: color-mix(in srgb, var(--accent) 11%, transparent);
  }
  .model-main {
    flex: 1;
    min-width: 0;
  }
  .name {
    font-size: 13.5px;
    font-weight: 600;
  }
  .meta {
    font-size: 11.5px;
    color: var(--text-faint);
    margin-top: 2px;
  }
  .progress {
    margin-top: 8px;
  }
  .dl,
  .use {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 12.5px;
    font-weight: 600;
    padding: 7px 12px;
    border-radius: 10px;
    background: var(--field-bg-hover);
    color: var(--text);
    transition:
      background 0.14s ease,
      color 0.14s ease,
      transform 0.12s ease;
  }
  .dl:hover {
    background: var(--accent-grad);
    color: white;
  }
  .use:hover {
    background: var(--accent);
    color: white;
  }
  .dl:active,
  .use:active {
    transform: scale(0.96);
  }
  .setup {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 11px 12px 11px 14px;
    border-color: color-mix(in srgb, var(--accent) 55%, transparent);
  }
  .dl.go {
    background: var(--accent-grad);
    color: white;
  }
  .name .optional {
    font-weight: 500;
    text-transform: uppercase;
    vertical-align: 1px;
  }
  .stop-dl {
    display: grid;
    place-items: center;
    width: 22px;
    height: 22px;
    border-radius: 7px;
    color: var(--text-faint);
  }
  .stop-dl:hover {
    color: var(--text);
    background: var(--field-bg-hover);
  }
  .pct {
    font-size: 12px;
    font-variant-numeric: tabular-nums;
    color: var(--text-dim);
    min-width: 34px;
    text-align: right;
  }
  .active {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: 12px;
    font-weight: 600;
    color: var(--accent);
    padding: 0 4px;
  }
</style>
