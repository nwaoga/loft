<script lang="ts">
  import { BRAINS } from "../brains";
  import { brainPrefs, brainConnections, refreshBrains, saveBrain } from "../brains.svelte";
  import { ui } from "../state.svelte";
  import { stopVoice } from "../voice/app-voice.svelte";
  const selected = $derived(BRAINS.find((p) => p.id === brainPrefs.provider)!);
  const status = $derived(brainConnections.statuses[brainPrefs.provider]);
  let copied = $state("");
  async function copy(text: string) {
    try { await navigator.clipboard.writeText(text); copied = "Copied"; }
    catch { copied = "Select and copy the command below."; }
  }
</script>

<div class="brain-settings">
  <div class="section-label">Brain</div>
  <p>Choose who answers typed and spoken questions. Voice recognition and file indexing stay on this computer.</p>
  <label>Answer with
    <select bind:value={brainPrefs.provider} disabled={ui.asking} onchange={() => { stopVoice(); saveBrain(); }}>
      {#each BRAINS as brain}<option value={brain.id}>{brain.name}</option>{/each}
    </select>
  </label>
  {#if brainPrefs.provider === "local"}
    <p>Uses the chat model selected below. Works offline.</p>
  {:else}
    <p class="cloud">Questions, recent conversation and relevant file excerpts are sent to {selected.name}. Its account limits and data policies apply. Loft keeps your chat history locally; the provider may retain its own records.</p>
    <label>Model ID (optional)
      <input value={brainPrefs.models[brainPrefs.provider]} disabled={ui.asking} maxlength="160" placeholder="Use the account default" oninput={(e) => { brainPrefs.models[brainPrefs.provider] = e.currentTarget.value.trim(); saveBrain(); }} />
    </label>
    <p>Leave blank for the CLI's default model. Model availability depends on your account.</p>
    <div class="connection" role="status">{status?.message ?? "Checking the connection…"}</div>
    {#if !status?.installed}
      <p>{selected.install}</p>
    {/if}
    <p>Sign in from your terminal, then refresh:</p>
    <div class="command"><code>{selected.login}</code><button onclick={() => copy(selected.login)}>Copy</button></div>
    {#if copied}<p role="status">{copied}</p>{/if}
    <p>Switching keeps the recent visible conversation. Provider-specific session state is not transferred. No automatic fallback sends your question to another provider.</p>
  {/if}
  <button disabled={brainConnections.checking} onclick={() => refreshBrains()}>{brainConnections.checking ? "Checking…" : "Refresh connections"}</button>
  {#if brainConnections.error}<p class="error">{brainConnections.error}</p>{/if}
</div>

<style>
  .brain-settings { display: flex; flex-direction: column; gap: 9px; }
  p, .connection { font-size: 12px; color: var(--text-dim); line-height: 1.5; }
  label { display: flex; flex-direction: column; gap: 5px; font-size: 13px; }
  select, input { color: var(--text); background: var(--field-bg); border: 1px solid var(--notch-border); border-radius: 7px; padding: 8px; }
  button { align-self: flex-start; padding: 7px 10px; border-radius: 7px; background: var(--raised); }
  .command { display: flex; align-items: center; justify-content: space-between; gap: 8px; }
  code { user-select: text; font-size: 12px; }
  .cloud { padding: 10px; border: 1px solid var(--notch-border); border-radius: 7px; }
</style>
