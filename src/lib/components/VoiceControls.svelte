<!--
  Hold to talk, its keyboard-friendly Start/Finish alternative, and Stop. Draws
  nothing while Voice is off. Keys are only taken while a button here has the
  focus, so Space in the question box still types a space.
-->
<script lang="ts">
  import { onDestroy } from "svelte";
  import { createHoldGesture } from "../voice/hold";
  import type { VoiceSnapshot } from "../voice/types";
  import Icon from "./Icon.svelte";

  let {
    voice,
    asking = false,
    onpress,
    onrelease,
    onstop,
  }: {
    voice: VoiceSnapshot;
    /** `ui.asking`: no new voice turn while an answer is being written. */
    asking?: boolean;
    onpress: () => void;
    onrelease: () => void;
    onstop: () => void;
  } = $props();

  const hold = createHoldGesture(
    () => onpress(),
    () => onrelease(),
  );
  onDestroy(hold.cancel);
  let talk = $state<HTMLButtonElement>();

  const capturing = $derived(voice.starting || voice.turn === "listening");
  const active = $derived(voice.starting || (voice.turn !== "idle" && voice.turn !== "error"));
  // Never disabled while capturing: the button must be able to hear the release.
  // While speaking, pressing ends playback and starts listening.
  const blocked = $derived(
    !capturing &&
      voice.turn !== "speaking" &&
      (voice.readiness !== "ready" || asking || voice.turn === "transcribing" || voice.turn === "thinking"),
  );
  const why = $derived(
    voice.readiness !== "ready"
      ? voice.readinessReason || "Voice is not ready."
      : blocked
        ? "Wait for the answer, or stop it."
        : "",
  );

  function pointerDown(e: PointerEvent) {
    const button = e.currentTarget as HTMLButtonElement;
    if (hold.pointerDown(e.pointerId, e.button)) button.setPointerCapture(e.pointerId);
  }
  function keyDown(e: KeyboardEvent) {
    if (hold.keyDown(e.key, e.repeat)) e.preventDefault(); // no click, no scroll
  }
  function keyUp(e: KeyboardEvent) {
    if (hold.keyUp(e.key)) e.preventDefault();
  }
</script>

<svelte:window onblur={hold.cancel} />

{#if voice.readiness !== "off"}
  <div class="controls">
    <button
      class="talk"
      bind:this={talk}
      class:held={capturing}
      aria-disabled={blocked}
      title={why || "Hold to talk"}
      onpointerdown={pointerDown}
      onpointerup={(e) => hold.pointerEnd(e.pointerId)}
      onpointercancel={(e) => hold.pointerEnd(e.pointerId)}
      onlostpointercapture={(e) => hold.pointerEnd(e.pointerId)}
      onkeydown={keyDown}
      onkeyup={keyUp}
      onblur={hold.cancel}
      oncontextmenu={(e) => e.preventDefault()}
    >
      <Icon name="mic" size={14} />
      Hold to talk
    </button>
    <!-- aria-disabled, not disabled, which would drop the focus mid-turn. The
         controller refuses a press it cannot take. -->
    <button class="plain" aria-disabled={blocked} title={why} onclick={() => (capturing ? onrelease() : onpress())}>
      {capturing ? "Finish" : "Start"}
    </button>
    {#if active}
      <button
        class="halt"
        onclick={() => {
          onstop();
          talk?.focus(); // this button is about to go
        }}
        title="Stop (Esc)"
      >
        <Icon name="stop" size={11} />
        Stop
      </button>
    {/if}
    {#if voice.readiness !== "ready"}<span class="why">{why}</span>{/if}
  </div>
{/if}

<style>
  .controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }
  button {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    padding: 0 12px;
    border-radius: 9px;
    border: 1px solid var(--border-strong);
    font-size: 12.5px;
    font-weight: 600;
  }
  button:hover:not([aria-disabled="true"]) {
    background: var(--field-bg-hover);
  }
  button[aria-disabled="true"] {
    opacity: 0.45;
    cursor: default;
  }
  .talk {
    touch-action: none; /* a long touch is a hold, not a scroll */
    user-select: none;
  }
  .talk.held {
    background: var(--raised);
    border-color: var(--accent);
  }
  .halt {
    background: var(--stop-bg);
    color: var(--stop-fg);
    border-color: transparent;
  }
  .halt:hover {
    background: var(--stop-bg);
    opacity: 0.85;
  }
  .why {
    font-size: 11.5px;
    color: var(--text-faint);
  }
</style>
