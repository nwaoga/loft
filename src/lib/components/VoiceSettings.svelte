<!-- The Voice section of Settings. Mounted by Settings.svelte. -->
<script lang="ts">
  import { cancelSpeechInstall, installSpeechAssets, onSpeechInstall, speechAssets } from "../voice/native";
  import { onDestroy } from "svelte";
  import { setVoicePrefs, voicePrefs, type ResponseStyle } from "../voice/prefs.svelte";
  import type { Readiness } from "../voice/types";

  let {
    readiness,
    reason = "",
    onchange,
    onpreview,
  }: {
    readiness: Readiness;
    reason?: string;
    /** A preference changed: the owner asks the provider for its status again. */
    onchange?: () => void;
    /** Speak a sample sentence. Without it there is no preview button. */
    onpreview?: () => void;
  } = $props();

  const STATUS: Record<Readiness, string> = {
    off: "Voice is off.",
    "missing-assets": "Speech files are not installed yet.",
    ready: "Speech on this computer is ready.",
    unavailable: "Voice is not available on this computer.",
  };
  const STYLES: { id: ResponseStyle; name: string; hint: string }[] = [
    { id: "standard", name: "Standard", hint: "Reads the answer's prose" },
    { id: "brief", name: "Brief", hint: "Reads the first useful sentence" },
  ];

  // The speech files are only ever downloaded from this button.
  let downloadBytes = $state(0);
  let installing = $state(false);
  let percent = $state(0);
  let installError = $state("");
  const megabytes = $derived(downloadBytes ? ` (${Math.round(downloadBytes / 1e6)} MB download)` : "");

  onDestroy(onSpeechInstall((received, total) => (percent = Math.round((received / Math.max(total, 1)) * 100))));
  $effect(() => {
    if (readiness !== "missing-assets") return;
    speechAssets()
      .then((a) => {
        downloadBytes = a.downloadBytes;
        installing ||= a.installing;
      })
      .catch(() => {});
  });

  async function install() {
    installing = true;
    percent = 0;
    installError = "";
    try {
      await installSpeechAssets();
    } catch (e) {
      installError = String(e);
    }
    installing = false;
    onchange?.();
  }

  function change(patch: Parameters<typeof setVoicePrefs>[0]) {
    setVoicePrefs(patch);
    onchange?.();
  }
</script>

<div class="voice-settings">
  <div class="section-label">Voice</div>

  <div class="row card">
    <div class="row-text">
      <div class="row-title">Voice</div>
      <div class="row-sub">
        Hold a button to ask out loud. Spoken questions are kept in chat history the same way typed ones are.
      </div>
    </div>
    <button
      class="switch"
      class:on={voicePrefs.enabled}
      role="switch"
      aria-checked={voicePrefs.enabled}
      aria-label="Voice"
      onclick={() => change({ enabled: !voicePrefs.enabled })}
    ><span></span></button>
  </div>

  {#if voicePrefs.enabled}
    <p class="status" role="status">{reason || STATUS[readiness]}</p>

    {#if readiness === "missing-assets"}
      <div class="row card">
        <div class="row-text">
          <div class="row-title">Speech files</div>
          <div class="row-sub">
            {installing ? `Downloading… ${percent}%` : `Recognition on this computer${megabytes}.`}
          </div>
          {#if installing}<progress max="100" value={percent} aria-label="Download progress"></progress>{/if}
          {#if installError}<div class="row-sub" role="alert">{installError}</div>{/if}
        </div>
        {#if installing}
          <button onclick={() => cancelSpeechInstall()}>Cancel</button>
        {:else}
          <button onclick={install}>{installError ? "Retry" : "Install"}</button>
        {/if}
      </div>
    {/if}

    <div class="row card">
      <div class="row-text">
        <div class="row-title">Spoken replies</div>
        <div class="row-sub">Read the answer to a spoken question aloud.</div>
      </div>
      <button
        class="switch"
        class:on={voicePrefs.spokenReplies}
        role="switch"
        aria-checked={voicePrefs.spokenReplies}
        aria-label="Spoken replies"
        onclick={() => change({ spokenReplies: !voicePrefs.spokenReplies })}
      ><span></span></button>
    </div>

    <div class="choices" role="radiogroup" aria-label="Response style">
      {#each STYLES as s (s.id)}
        <button
          class="choice card"
          class:selected={voicePrefs.style === s.id}
          role="radio"
          aria-checked={voicePrefs.style === s.id}
          onclick={() => change({ style: s.id })}
        >
          <span class="row-title">{s.name}</span>
          <span class="row-sub">{s.hint}</span>
        </button>
      {/each}
    </div>
    <p class="status">The written answer and its sources are the same in either style.</p>

    {#if onpreview}
      <button class="preview card" disabled={readiness !== "ready"} onclick={onpreview}>Preview the voice</button>
    {/if}
  {/if}
</div>

<style>
  .voice-settings {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 10px 12px 10px 14px;
  }
  .row-text {
    flex: 1;
    min-width: 0;
  }
  .row-title {
    font-size: 13.5px;
    font-weight: 600;
  }
  .row-sub {
    font-size: 11.5px;
    color: var(--text-faint);
  }
  .status {
    padding: 0 4px;
    font-size: 11.5px;
    color: var(--text-dim);
  }
  .switch {
    flex: none;
    width: 38px;
    height: 22px;
    padding: 2px;
    border-radius: 11px;
    background: var(--raised);
    box-shadow: inset 0 0 0 1px var(--notch-border);
  }
  .switch span {
    display: block;
    width: 18px;
    height: 18px;
    border-radius: 50%;
    background: #fff;
    box-shadow: 0 1px 3px rgba(0, 0, 0, 0.35);
    transition: transform 0.18s var(--ease);
  }
  .switch.on {
    background: var(--accent);
    box-shadow: none;
  }
  .switch.on span {
    transform: translateX(16px);
  }
  .choices {
    display: grid;
    grid-template-columns: repeat(2, 1fr);
    gap: 8px;
  }
  .choice {
    display: flex;
    flex-direction: column;
    padding: 9px 11px;
    text-align: left;
  }
  .choice.selected {
    border-color: color-mix(in srgb, var(--accent) 60%, transparent);
    background: color-mix(in srgb, var(--accent) 12%, transparent);
  }
  .preview {
    padding: 9px 12px;
    font-size: 13px;
    font-weight: 600;
  }
  .preview:disabled {
    opacity: 0.45;
    cursor: default;
  }
</style>
