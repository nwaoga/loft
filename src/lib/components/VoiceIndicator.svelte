<!--
  What the voice turn is doing. "strip" is a row for the open panel, with words
  and a Stop button; "edge" is a thin line inside the collapsed pill. Both are
  a fixed size and animate only transforms, so nothing is resized as they move.
-->
<script lang="ts">
  import type { TurnState, VoiceError } from "../voice/types";
  import Icon from "./Icon.svelte";

  let {
    state,
    level = 0,
    starting = false,
    error = null,
    variant = "strip",
    vertical = false,
    visible = true,
    onstop,
  }: {
    /** `visualState(turn, ui.asking)`. */
    state: TurnState;
    level?: number;
    starting?: boolean;
    error?: VoiceError | null;
    variant?: "strip" | "edge";
    /** An edge on the upright pill of the right-hand placement. */
    vertical?: boolean;
    /** False while the panel or window is hidden: animation stops. */
    visible?: boolean;
    /** Shown as a square Stop button while an answer is read aloud. */
    onstop?: () => void;
  } = $props();

  const LABELS: Record<TurnState, string> = {
    idle: "",
    listening: "Listening",
    transcribing: "Transcribing…",
    thinking: "Thinking…",
    speaking: "Speaking",
    error: "",
  };
  const label = $derived(starting ? "Waiting for the microphone…" : LABELS[state]);

  /** How tall each bar stands for one level: taller towards the middle. */
  const SHAPE = [0.45, 0.7, 0.9, 1, 0.8, 0.95, 0.65, 0.5];
</script>

<div class="voice {variant} {state}" class:vertical class:paused={!visible}>
  <span class="graphic" aria-hidden="true">
    {#if state === "listening"}
      {#each SHAPE as s}<i class="level" style="--h:{0.15 + 0.85 * level * s}"></i>{/each}
    {:else if state === "speaking"}
      {#each SHAPE as _, n}<i class="wave" style="--n:{n}"></i>{/each}
    {:else if state === "thinking" || state === "transcribing"}
      <span class="sweep"></span>
    {/if}
  </span>

  <!-- Always present, so a screen reader hears the change. -->
  <span class="words" role="status">
    {#if state === "error" && error}
      <span class="reason">{error.reason}</span>
      <span class="recovery">{error.recovery}</span>
    {:else}
      {label}
    {/if}
  </span>

  {#if variant === "strip" && state === "speaking" && onstop}
    <button class="stop" onclick={onstop} aria-label="Stop speaking" title="Stop speaking">
      <Icon name="stop" size={12} />
    </button>
  {/if}
</div>

<style>
  .strip {
    position: relative;
    display: flex;
    align-items: center;
    gap: 9px;
    min-height: 28px;
    font-size: 12.5px;
    color: var(--text-dim);
  }
  /* Idle: a thin quiet edge. */
  .strip.idle::after,
  .edge.idle::after {
    content: "";
    position: absolute;
    inset: auto 0 0 0;
    height: 1px;
    background: color-mix(in srgb, var(--accent) 35%, transparent);
  }
  .edge {
    position: absolute;
    left: 14px;
    right: 14px;
    bottom: 1px;
    height: 10px;
    pointer-events: none;
  }
  .edge .words {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
  }
  .edge.error::after {
    content: "";
    position: absolute;
    inset: auto 0 0 0;
    height: 2px;
    background: var(--warn);
  }
  .edge.vertical {
    left: 1px;
    right: auto;
    top: 14px;
    bottom: 14px;
    width: 10px;
    height: auto;
  }
  .edge.vertical.idle::after,
  .edge.vertical.error::after {
    inset: 0 auto 0 0;
    width: 1px;
    height: auto;
  }
  .edge.vertical.error::after {
    width: 2px;
  }

  .graphic {
    display: flex;
    flex: none;
    align-items: center;
    justify-content: center;
    gap: 3px;
    width: 56px;
    height: 20px;
    overflow: hidden;
  }
  .idle .graphic,
  .error .graphic {
    display: none;
  }
  .edge .graphic {
    width: 100%;
    height: 100%;
    align-items: flex-end;
  }
  .edge.vertical .graphic {
    flex-direction: column;
    align-items: flex-start;
  }

  /* Listening: upright bars that follow the microphone. */
  .level {
    width: 4px;
    height: 100%;
    border-radius: 2px;
    background: var(--accent);
    transform: scaleY(var(--h));
    transition: transform 0.08s linear;
  }
  .edge .level {
    transform-origin: bottom;
  }
  .edge.vertical .level {
    width: 100%;
    height: 4px;
    transform: scaleX(var(--h));
    transform-origin: left;
  }

  /* Speaking: a row of dots that swell in turn, unlike the listening bars. */
  .wave {
    width: 5px;
    height: 5px;
    border-radius: 50%;
    background: var(--text);
    animation: wave 0.9s ease-in-out infinite;
    animation-delay: calc(var(--n) * -0.11s);
  }
  @keyframes wave {
    50% {
      transform: scale(0.5) translateY(-6px);
    }
  }
  .edge.vertical .wave {
    animation-name: wave-upright;
  }
  @keyframes wave-upright {
    50% {
      transform: scale(0.5) translateX(6px);
    }
  }

  /* Thinking and transcribing: a slow highlight crossing a line. */
  .sweep {
    position: relative;
    width: 100%;
    height: 2px;
    overflow: hidden;
    background: var(--field-bg-hover);
  }
  .sweep::after {
    content: "";
    position: absolute;
    inset: 0;
    background: linear-gradient(90deg, transparent, var(--accent), transparent);
    animation: sweep 2.4s ease-in-out infinite;
  }
  @keyframes sweep {
    from {
      transform: translateX(-100%);
    }
    to {
      transform: translateX(100%);
    }
  }
  .edge.vertical .sweep {
    width: 2px;
    height: 100%;
  }
  .edge.vertical .sweep::after {
    background: linear-gradient(180deg, transparent, var(--accent), transparent);
    animation-name: sweep-upright;
  }
  @keyframes sweep-upright {
    from {
      transform: translateY(-100%);
    }
    to {
      transform: translateY(100%);
    }
  }

  .words {
    flex: 1;
    min-width: 0;
  }
  .reason,
  .recovery {
    display: block;
    line-height: 1.35;
  }
  .reason {
    color: var(--warn);
    font-weight: 600;
  }

  .stop {
    display: grid;
    flex: none;
    place-items: center;
    width: 28px;
    height: 28px;
    border-radius: 6px;
    background: var(--stop-bg);
    color: var(--stop-fg);
  }

  .paused *,
  .paused *::after {
    animation-play-state: paused !important;
  }
  @media (prefers-reduced-motion: reduce) {
    .wave,
    .sweep::after {
      animation: none !important;
    }
    .level {
      transition: none;
    }
  }
</style>
