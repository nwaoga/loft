<!--
  Loft Presence, simulated: http://localhost:1420/voice-demo.html while
  `npm run dev` runs. No microphone, speaker or model. Typed questions go
  through the real Ask panel (with browser mock data). Spoken ones get a canned
  answer here and do not appear in the chat: joining the two is the
  integrator's work.
-->
<script lang="ts">
  import { onMount } from "svelte";
  import Ask from "../lib/components/Ask.svelte";
  import VoiceControls from "../lib/components/VoiceControls.svelte";
  import VoiceIndicator from "../lib/components/VoiceIndicator.svelte";
  import VoiceSettings from "../lib/components/VoiceSettings.svelte";
  import { ui } from "../lib/state.svelte";
  import { THEMES, setTheme, theme } from "../lib/theme.svelte";
  import { createVoiceController, visualState } from "../lib/voice/controller";
  import { setVoicePrefs, voicePrefs } from "../lib/voice/prefs.svelte";
  import { createSimulatedAdapter, type SimulatedStep } from "../lib/voice/simulated";
  import type { AskOutcome, Readiness } from "../lib/voice/types";

  const DELAY: Record<SimulatedStep, number> = { start: 300, finish: 900, speak: 4000 };
  const pause = (ms: number) => new Promise<void>((done) => setTimeout(done, ms));
  const adapter = createSimulatedAdapter({ wait: (step) => pause(DELAY[step]) });

  /** What the pretend provider reports while Voice is on. */
  let provider = $state<Readiness>("ready");
  let visible = $state(true);
  let question = $state("");

  let answering: ((outcome: AskOutcome) => void) | null = null;
  const controller = createVoiceController({
    adapter,
    ask: {
      busy: () => ui.asking || answering !== null,
      session: () => 0,
      submit(text) {
        question = text;
        return new Promise<AskOutcome>((done) => {
          answering = done;
          setTimeout(() => finish("complete"), 2500);
        });
      },
      async cancel() {
        finish("stopped");
      },
    },
    spokenReplies: () => voicePrefs.spokenReplies,
    speechText: (answer) => answer,
    onChange: (next) => (voice = next),
  });
  let voice = $state(controller.snapshot());
  const shown = $derived(visualState(voice.turn, ui.asking));

  function finish(status: AskOutcome["status"]) {
    answering?.({ status, answer: "Sales queue locally, and points are added when the connection returns." });
    answering = null;
  }

  function refresh() {
    adapter.setStatus({ readiness: voicePrefs.enabled ? provider : "off" });
    controller.refresh();
  }

  onMount(() => {
    // The demo starts with Voice on; the app starts with it off.
    setVoicePrefs({ enabled: true });
    refresh();
    // Pretend microphone loudness, about 20 times a second.
    const meter = setInterval(() => {
      if (voice.turnId && voice.turn === "listening") adapter.emitLevel(voice.turnId, 0.2 + Math.random() * 0.8);
    }, 50);
    return () => {
      clearInterval(meter);
      controller.dispose();
    };
  });
</script>

<svelte:window onkeydown={(e) => e.key === "Escape" && controller.stop()} />

<main class="scroll">
  <div class="options">
    <label>Theme
      <select value={theme.id} onchange={(e) => setTheme(e.currentTarget.value as typeof theme.id)}>
        {#each THEMES as t (t.id)}<option value={t.id}>{t.name}</option>{/each}
      </select>
    </label>
    <label>Provider
      <select bind:value={provider} onchange={refresh}>
        <option value="ready">ready</option>
        <option value="missing-assets">missing assets</option>
        <option value="unavailable">unavailable</option>
      </select>
    </label>
    <button onclick={() => adapter.failNext("start", "Microphone permission was denied.")}>Fail next capture</button>
    <button onclick={() => adapter.failNext("speak", "No offline voice is installed.")}>Fail next playback</button>
    <label><input type="checkbox" bind:checked={visible} /> Panel visible</label>
  </div>

  <div class="pills">
    <div class="pill">
      <span>Loft</span>
      <VoiceIndicator variant="edge" state={shown} level={voice.level} starting={voice.starting} error={voice.error} {visible} />
    </div>
    <div class="pill upright">
      <span>Loft</span>
      <VoiceIndicator variant="edge" vertical state={shown} level={voice.level} starting={voice.starting} error={voice.error} {visible} />
    </div>
  </div>

  <div class="panel">
    <VoiceIndicator state={shown} level={voice.level} starting={voice.starting} error={voice.error} {visible} onstop={controller.stop} />
    <div class="ask-area"><Ask ready voiceUi={false} /></div>
    <VoiceControls {voice} asking={ui.asking} onpress={controller.press} onrelease={controller.release} onstop={controller.stop} />
    {#if question}<p class="heard">Simulated transcript: {question}</p>{/if}
  </div>

  <div class="panel settings">
    <VoiceSettings readiness={voice.readiness} reason={voice.readinessReason} onchange={refresh} />
  </div>
</main>

<style>
  main {
    display: flex;
    flex-wrap: wrap;
    justify-content: center;
    align-content: flex-start;
    gap: 16px;
    width: 100%;
    height: 100%;
    padding: 16px;
    background: #3a3f55;
  }
  .options,
  .pills {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: center;
    gap: 14px;
    width: 100%;
    font-size: 12.5px;
    color: #fff;
  }
  .options button,
  .options select {
    color: #000;
    background: #fff;
    border-radius: 6px;
    padding: 2px 8px;
  }
  .pill {
    position: relative;
    display: flex;
    align-items: center;
    width: 236px;
    height: 36px;
    padding: 0 15px 1px;
    border-radius: 0 0 var(--radius-pill) var(--radius-pill);
    background: var(--notch);
    color: var(--text);
    font-weight: 650;
  }
  .pill.upright {
    flex-direction: column;
    justify-content: center;
    width: 36px;
    height: 190px;
    padding: 0;
    border-radius: var(--radius-pill) 0 0 var(--radius-pill);
  }
  .pill.upright span {
    writing-mode: vertical-rl;
  }
  .panel {
    display: flex;
    flex-direction: column;
    gap: 10px;
    width: 460px;
    height: 520px;
    padding: 14px;
    border-radius: var(--radius-panel);
    background: var(--notch);
    color: var(--text);
  }
  .ask-area {
    flex: 1;
    min-height: 0;
  }
  .settings {
    width: 360px;
  }
  .heard {
    font-size: 11.5px;
    color: var(--text-faint);
  }
</style>
